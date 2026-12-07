//! rebar3 project detection (`rebar.config`).
//!
//! Recognises single-app and multi-app rebar3 projects. Does not invoke
//! rebar3 or the Erlang VM. Discovery reads `rebar.config` and
//! `src/*.app.src` as Erlang terms, as rebar3 reads them with
//! `file:consult/1`; `rebar.config.script` is not evaluated.
//!
//! ## App name (single-app, in order)
//!
//! 1. `{application, my_app, [...]}` in `src/*.app.src`.
//! 2. Directory name fallback, also used when no `.app.src` file parses.
//!
//! rebar3 derives the app name exclusively from `.app.src` per
//! `rebar_app_discover.erl::create_app_info/3`; `{app_name, _}` is not a
//! recognised `rebar.config` key and is not used here.
//!
//! ## Multi-app detection
//!
//! A `{project_app_dirs, _}` term in `rebar.config` (the canonical rebar3
//! key; see `rebar_dir:project_app_dirs/2`), OR an `apps/` subdirectory
//! existing at the project root.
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
//!
//! ## Dependency extraction
//!
//! The `{deps, [...]}` term in the root `rebar.config` lists the direct
//! dependencies. Each entry is one of:
//!
//! - A version-pinned hex dep: `{cowboy, "2.9.0"}` -> registry + requirement.
//! - A bare atom: `ranch` -> registry, no requirement (rebar3 resolves to
//!   the latest hex release).
//! - A source-tuple dep: `{dep, {git, "url", {tag, "1.0"}}}`,
//!   `{dep, {hg, "url", {branch, "b"}}}`, `{dep, {path, "../dep"}}`.
//! - The verbose hex form `{dep, {pkg, hex_name}, "1.0"}` and the
//!   `{dep, ".*", {git, ...}}` regex-constrained form are recognised; the
//!   leading version-regex is ignored (rebar3 ignores it for resolution too).
//!
//! Deps are read from the root `rebar.config` only. rebar3 merges per-app
//! `apps/<app>/rebar.config` deps with root deps at build time, and the
//! merge precedence is non-obvious to model statically; the root deps are
//! the common single-config case.

use std::path::{Path, PathBuf};

use erly_etf::Term;
use erly_etf::consult::{parse_terms, print_term};

use super::error::{ProjectError, io_err, metadata_or_none};
use super::types::{App, BeamDir, BuildTool, Dep, DepSource, Project, SourceRoot};
use crate::rel::as_proper_list;

/// Detect a rebar3 project at `root`.
///
/// Returns `Ok(Some(project))` when `rebar.config` is present.
/// Returns `Ok(None)` when `rebar.config` is absent (not a rebar3 project).
/// Returns `Err(_)` when `rebar.config` is present but cannot be read, or
/// is not a sequence of Erlang terms (rebar3 refuses such a file too).
pub fn detect_rebar3(root: &Path) -> Result<Option<Project>, ProjectError> {
    let rebar_config = root.join("rebar.config");
    let Some(meta) = metadata_or_none(&rebar_config)? else {
        return Ok(None);
    };
    if !meta.is_file() {
        // A deliberate non-file (e.g. a directory named rebar.config) is
        // not a rebar3 project.
        return Ok(None);
    }

    let bytes = std::fs::read(&rebar_config).map_err(|e| io_err(rebar_config.clone(), e))?;
    let config = parse_terms(&bytes).map_err(|source| ProjectError::Rebar3ConfigParse {
        path: rebar_config,
        source,
    })?;

    let project = if is_multi_app(root, &config) {
        load_multi_app(root, &config)?
    } else {
        load_single_app(root, &config)?
    };

    Ok(Some(project))
}

// -- internal helpers ---------------------------------------------------------

/// The value of the first top-level `{key, Value}` term of `config`.
fn config_value<'a>(config: &'a [Term], key: &str) -> Option<&'a Term> {
    config.iter().find_map(|term| match term {
        Term::Tuple(elems) => match elems.as_slice() {
            [Term::Atom(k), value] if k.as_str() == key => Some(value),
            _ => None,
        },
        _ => None,
    })
}

/// Multi-app if `rebar.config` sets `project_app_dirs` OR an `apps/`
/// subdirectory exists at the project root.
///
/// `project_app_dirs` is the canonical rebar3 multi-app config key
/// (`rebar_dir:project_app_dirs/2`; default `["apps/*", "lib/*", "."]`).
/// Discovery follows only the conventional `apps/` directory: a custom
/// `project_app_dirs` value selects multi-app mode, but its configured
/// application roots are not followed.
fn is_multi_app(root: &Path, config: &[Term]) -> bool {
    config_value(config, "project_app_dirs").is_some() || root.join("apps").is_dir()
}

/// The application name `{application, Name, _}` declared by the first
/// `src/*.app.src` file that parses.
///
/// Returns `None` when `src_dir` does not exist or cannot be read, or when
/// no `.app.src` file in it declares an application; the caller then falls
/// back to the directory name, as rebar3 does for the vast majority of
/// projects.
/// The application name declared by the single `.app.src` file in `src_dir`.
///
/// Pinned rebar3 refuses a `src/` directory carrying more than one
/// `.app.src` file before it consults any of their contents
/// (`rebar_app_discover.erl` throws `multiple_app_files`), so the file
/// count is checked first and the conflict surfaces as
/// [`ProjectError::Rebar3MultipleAppSrc`] with the descriptor paths in
/// deterministic (sorted) order, whether or not the declarations agree.
///
/// Returns `Ok(None)` when no descriptor exists (the caller falls back
/// to the directory name, as rebar3 does for the vast majority of
/// projects), when the single descriptor does not parse as an
/// application declaration, or when `src_dir` does not exist or cannot
/// be read.
fn app_name_from_app_src(root: &Path, src_dir: &Path) -> Result<Option<String>, ProjectError> {
    let Ok(rd) = std::fs::read_dir(src_dir) else {
        return Ok(None);
    };
    let mut descriptors: Vec<String> = rd
        .flatten()
        .filter_map(|entry| entry.path().to_str().map(str::to_owned))
        .filter(|path| path.ends_with(".app.src"))
        .collect();
    descriptors.sort();
    match descriptors.as_slice() {
        [] => Ok(None),
        [one] => {
            let Some(content) = std::fs::read(one).ok() else {
                return Ok(None);
            };
            Ok(app_src_name(&content))
        }
        _ => Err(ProjectError::Rebar3MultipleAppSrc {
            root: root.to_path_buf(),
            descriptors,
        }),
    }
}

/// The name in the `{application, Name, _}` term an `.app.src` file holds.
fn app_src_name(content: &[u8]) -> Option<String> {
    let terms = parse_terms(content).ok()?;
    let Term::Tuple(elems) = terms.first()? else {
        return None;
    };
    match elems.as_slice() {
        [Term::Atom(tag), Term::Atom(name), _]
            if tag.as_str() == "application" && !name.as_str().is_empty() =>
        {
            Some(name.as_str().to_owned())
        }
        _ => None,
    }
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
fn resolve_app_name(root: &Path) -> Result<String, ProjectError> {
    if let Some(name) = app_name_from_app_src(root, &root.join("src"))? {
        return Ok(name);
    }
    dir_name_str(root).ok_or_else(|| ProjectError::Rebar3AppNameUnknown {
        root: root.to_path_buf(),
    })
}

fn load_single_app(root: &Path, config: &[Term]) -> Result<Project, ProjectError> {
    let name = resolve_app_name(root)?;

    Ok(Project {
        name: name.clone(),
        root: root.to_path_buf(),
        build_tool: BuildTool::Rebar3,
        apps: vec![App {
            name: name.clone(),
            root: root.to_path_buf(),
        }],
        deps: parse_deps(config),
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

fn load_multi_app(root: &Path, config: &[Term]) -> Result<Project, ProjectError> {
    // Honor or refuse the configured roots: discovery follows only the
    // conventional `apps/` directory, so a `project_app_dirs` value naming
    // anything else (including rebar3's default `lib/*` and `.` entries)
    // must surface as a typed error rather than a silently empty inventory.
    // A proper list whose entries are all exactly `apps/*` names the
    // directory discovery already follows.
    if let Some(value) = config_value(config, "project_app_dirs") {
        let configured: Option<Vec<String>> = as_proper_list(value)
            .and_then(|items| items.iter().map(as_string).collect::<Option<Vec<_>>>());
        match configured {
            Some(dirs) if !dirs.is_empty() && dirs.iter().all(|d| d == "apps/*") => {}
            other => {
                return Err(ProjectError::Rebar3UnsupportedAppDirs {
                    configured: other.unwrap_or_else(|| vec![print_term(value)]),
                });
            }
        }
    }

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
            let app_name: String = app_name_from_app_src(&entry_path, &entry_path.join("src"))?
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
        deps: parse_deps(config),
        source_roots,
        beam_dirs,
        gleam_artefact_dirs: Vec::new(),
    })
}

// -- dependency extraction ----------------------------------------------------

/// The direct dependencies of the `{deps, [...]}` term in `config`.
///
/// Returns an empty vec when there is no `{deps, ...}` term, when it is not
/// a proper list, or when it is empty. A list entry that is neither an
/// atom nor a tuple starting with an atom is skipped.
fn parse_deps(config: &[Term]) -> Vec<Dep> {
    config_value(config, "deps")
        .and_then(as_proper_list)
        .map(|entries| entries.iter().filter_map(dep_from_term).collect())
        .unwrap_or_default()
}

/// Interpret one element of the `deps` list as a [`Dep`].
fn dep_from_term(term: &Term) -> Option<Dep> {
    match term {
        // Bare atom dep: `ranch` -> latest hex release, no requirement.
        Term::Atom(name) => Some(Dep {
            name: name.as_str().to_owned(),
            requirement: None,
            source: DepSource::Registry,
            root: None,
        }),
        Term::Tuple(elems) => {
            let Some((Term::Atom(name), rest)) = elems.split_first() else {
                return None;
            };
            // The shape after the name determines the source. rebar3 accepts:
            //   {name, "1.0"}                     hex, pinned version
            //   {name, {git|hg, "url"}}           vcs, default ref
            //   {name, {git|hg, "url", Ref}}      vcs, explicit ref
            //   {name, {path, "../p"}}            local path
            //   {name, {pkg, hex_name}, "1.0"}    hex under an alias
            //   {name, "vsn-regex", {git, ...}}   legacy regex-constrained vcs
            // The first string is the version requirement (unless it is a
            // vcs regex preceding a source tuple), and the first source
            // tuple sets the source kind.
            let (source, requirement) = classify_rebar_source(rest);
            Some(Dep {
                name: name.as_str().to_owned(),
                requirement,
                source,
                root: None,
            })
        }
        _ => None,
    }
}

/// Classify the trailing elements of a rebar3 dep tuple into a source + an
/// optional version requirement.
fn classify_rebar_source(rest: &[Term]) -> (DepSource, Option<String>) {
    let source_tuple = rest.iter().find_map(|t| match t {
        Term::Tuple(inner) => match inner.split_first() {
            Some((Term::Atom(tag), fields)) => Some(match tag.as_str() {
                "git" | "git_subdir" => vcs_source(tag.as_str(), fields, false),
                "hg" => vcs_source("hg", fields, true),
                "path" => match fields.first().and_then(as_string) {
                    Some(path) => DepSource::Path(PathBuf::from(path)),
                    None => DepSource::Unknown("path".to_string()),
                },
                // `{pkg, hex_name}` -- hex alias; treated as registry.
                "pkg" => DepSource::Registry,
                other => DepSource::Unknown(other.to_string()),
            }),
            _ => None,
        },
        _ => None,
    });

    match source_tuple {
        // VCS / path source: no plain version requirement (the version, if
        // any, is the regex string rebar3 ignores).
        Some(source @ (DepSource::Git { .. } | DepSource::Hg { .. } | DepSource::Path(_))) => {
            (source, None)
        }
        // pkg/unknown source tuple may still pair with a pinned version string.
        Some(source) => (source, first_string(rest)),
        // No source tuple: a pinned hex version, e.g. `{cowboy, "2.9.0"}`.
        None => (DepSource::Registry, first_string(rest)),
    }
}

/// Build a [`DepSource::Git`] / [`DepSource::Hg`] from the fields after the
/// `git`, `git_subdir` or `hg` tag: `"url"` and an optional ref. Without a
/// string URL the source is [`DepSource::Unknown`] carrying `tag`.
fn vcs_source(tag: &str, fields: &[Term], hg: bool) -> DepSource {
    let Some(url) = fields.first().and_then(as_string) else {
        return DepSource::Unknown(tag.to_string());
    };
    let reference = fields.get(1).and_then(ref_string);
    if hg {
        DepSource::Hg { url, reference }
    } else {
        DepSource::Git { url, reference }
    }
}

/// Extract the ref string from a rebar3 vcs ref term.
///
/// rebar3 spells the ref as `{tag, "1.0"}`, `{branch, "main"}`, `{ref, "sha"}`,
/// or a bare `"sha"` string. We return the inner string for the tuple forms
/// and the string itself for the bare form.
fn ref_string(term: &Term) -> Option<String> {
    match term {
        Term::Tuple(inner) => inner.get(1).and_then(as_string),
        other => as_string(other),
    }
}

/// The first string in a slice.
fn first_string(terms: &[Term]) -> Option<String> {
    terms.iter().find_map(as_string)
}

/// The text of a string term (a charlist or a UTF-8 binary).
fn as_string(term: &Term) -> Option<String> {
    erly_etf::decode_string(term).ok()
}

// -- unit tests ---------------------------------------------------------------

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    fn app_name(src: &str) -> Option<String> {
        app_src_name(src.as_bytes())
    }

    /// Dependencies of `src` read as a `rebar.config`.
    fn deps(src: &str) -> Vec<Dep> {
        parse_deps(&parse_terms(src.as_bytes()).unwrap())
    }

    fn dep(deps: &[Dep], name: &str) -> Dep {
        deps.iter()
            .find(|d| d.name == name)
            .cloned()
            .expect("dep present in list")
    }

    // app.src name -------------------------------------------------------------

    #[test]
    fn app_src_name_basic() {
        let src = "{application, my_app, [\n  {vsn, \"1.0.0\"}\n]}.\n";
        assert_eq!(app_name(src), Some("my_app".to_string()));
    }

    #[test]
    fn app_src_name_missing() {
        assert_eq!(app_name("{erl_opts, [debug_info]}.\n"), None);
        assert_eq!(app_name("{application, my_app, [}.\n"), None);
    }

    #[test]
    fn app_src_name_ignores_a_commented_out_tuple() {
        let src = "% {application, old_app, [{vsn, \"0.1.0\"}]}.\n{application, new_app, [\n  {vsn, \"1.0.0\"}\n]}.\n";
        assert_eq!(app_name(src), Some("new_app".to_string()));
    }

    #[test]
    fn app_src_name_spans_lines_and_comments() {
        // Formatters and hand edits split the tuple; the name is one term.
        let src = "{application,\n  % the app\n  my_app,\n  [{vsn, \"1.0.0\"}]}.\n";
        assert_eq!(app_name(src), Some("my_app".to_string()));
    }

    #[test]
    fn app_src_name_quoted_atoms() {
        for (atom, name) in [
            ("'My-App'", "My-App"),
            ("'my_app@host'", "my_app@host"),
            ("'It\\'s_Mine'", "It's_Mine"),
            ("'caf\u{e9}'", "caf\u{e9}"),
            ("my@app", "my@app"),
        ] {
            let src = format!("{{application, {atom}, []}}.\n");
            assert_eq!(app_name(&src).as_deref(), Some(name), "{atom}");
        }
    }

    #[test]
    fn app_src_name_reads_past_an_external_fun() {
        // OTP's file:consult/1 accepts `fun M:F/A` literals in env values.
        let src = "{application, x, [{env, [{k, fun erlang:length/1}]}]}.\n";
        assert_eq!(app_name(src), Some("x".to_string()));
    }

    #[test]
    fn detect_rebar3_reads_a_config_holding_an_external_fun() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("rebar.config"),
            "{custom, fun erlang:length/1}.\n{deps, [ranch]}.\n",
        )
        .unwrap();
        let project = detect_rebar3(dir.path()).unwrap().unwrap();
        let names: Vec<&str> = project.deps.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["ranch"]);
    }

    #[test]
    fn app_src_name_is_an_atom_not_a_variable() {
        // `My_app` is an Erlang variable, not an atom: not a term file.
        assert_eq!(app_name("{application, My_app, []}.\n"), None);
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
        let name = dir_name_str(dir.path()).unwrap();
        assert_eq!(project.build_tool, BuildTool::Rebar3);
        assert_eq!(app_names(&project), [name.as_str()]);
        assert_eq!(
            project.source_roots,
            ["src", "include"].map(|p| SourceRoot {
                path: dir.path().join(p),
                app: Some(name.clone()),
            })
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

    fn app_names(project: &Project) -> Vec<&str> {
        project.apps.iter().map(|a| a.name.as_str()).collect()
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
        assert_eq!(app_names(&project), ["core", "web"]);
        // 2 apps * 2 source roots each.
        assert_eq!(project.source_roots.len(), 4);
        assert_eq!(project.beam_dirs.len(), 2);
    }

    /// Two `.app.src` files in one application make the identity
    /// ambiguous whether or not they agree; pinned rebar3 refuses the
    /// directory before consulting any descriptor
    /// (`multiple_app_files`), so discovery fails loud with the
    /// conflicting descriptor paths in sorted order.
    #[test]
    fn multiple_app_src_declarations_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("rebar.config"),
            "{erl_opts, [debug_info]}.\n",
        )
        .unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("zzz.app.src"),
            "{application, from_zzz, [{vsn, \"0.1.0\"}]}.\n",
        )
        .unwrap();
        std::fs::write(
            src.join("aaa.app.src"),
            "{application, from_aaa, [{vsn, \"0.1.0\"}]}.\n",
        )
        .unwrap();

        let err = detect_rebar3(dir.path()).unwrap_err();
        let ProjectError::Rebar3MultipleAppSrc { descriptors, .. } = err else {
            panic!("expected Rebar3MultipleAppSrc, got {err:?}");
        };
        // Order-independent: the error carries both descriptor paths, sorted.
        let expected: Vec<String> = [src.join("aaa.app.src"), src.join("zzz.app.src")]
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        assert_eq!(descriptors, expected);
    }

    /// Two `.app.src` files agreeing on the name are still rejected: the
    /// file count is checked before any descriptor is consulted, as the
    /// pinned rebar3 does.
    #[test]
    fn agreeing_app_src_declarations_are_still_rejected() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("rebar.config"),
            "{erl_opts, [debug_info]}.\n",
        )
        .unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        for file in ["zzz.app.src", "aaa.app.src"] {
            std::fs::write(
                src.join(file),
                "{application, same_app, [{vsn, \"0.1.0\"}]}.\n",
            )
            .unwrap();
        }

        let err = detect_rebar3(dir.path()).unwrap_err();
        assert!(
            matches!(err, ProjectError::Rebar3MultipleAppSrc { .. }),
            "expected Rebar3MultipleAppSrc, got {err:?}"
        );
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

    /// A `project_app_dirs` value naming roots discovery does not follow
    /// must surface as the typed unsupported-layout error, not a
    /// silently empty inventory for a project that has apps under the
    /// configured root.
    #[test]
    fn unsupported_project_app_dirs_layout_is_a_typed_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("rebar.config"),
            "{project_app_dirs, [\"components/*\"]}.\n",
        )
        .unwrap();
        let app_dir = dir.path().join("components").join("myapp");
        std::fs::create_dir_all(app_dir.join("src")).unwrap();
        std::fs::write(
            app_dir.join("src").join("myapp.app.src"),
            "{application, myapp, [{vsn, \"0.1.0\"}]}.\n",
        )
        .unwrap();

        let err = detect_rebar3(dir.path()).unwrap_err();
        let ProjectError::Rebar3UnsupportedAppDirs { configured } = err else {
            panic!("expected Rebar3UnsupportedAppDirs, got {err:?}");
        };
        // Order-independent: the error names the configured layout.
        assert_eq!(configured, vec!["components/*".to_string()]);
    }

    #[test]
    fn commented_project_app_dirs_is_not_multi_app() {
        let dir = tempfile::tempdir().unwrap();
        let config =
            parse_terms(b"% {project_app_dirs, [\"apps/*\"]}.\n{erl_opts, [debug_info]}.\n")
                .unwrap();
        assert!(!is_multi_app(dir.path(), &config));
        // Nor is the key mentioned inside another term's value.
        let config = parse_terms(b"{erl_opts, [{d, project_app_dirs}]}.\n").unwrap();
        assert!(!is_multi_app(dir.path(), &config));
    }

    #[test]
    fn detect_rebar3_rejects_a_config_rebar3_cannot_read() {
        // rebar3 reads rebar.config with file:consult/1 and stops on a
        // syntax error; so does detection, instead of reading part of it.
        for config in [
            "{deps, [{cowboy, \"2.9.0\"}",
            "{deps, [cowboy]}",
            "{deps, [Cowboy]}.\n",
        ] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("rebar.config"), config).unwrap();
            let err = detect_rebar3(dir.path()).unwrap_err();
            assert!(
                matches!(&err, ProjectError::Rebar3ConfigParse { path, .. } if *path == dir.path().join("rebar.config")),
                "{config}: {err:?}"
            );
        }
    }

    // parse_deps (rebar.config) -----------------------------------------------

    #[test]
    fn parse_deps_pinned_hex_version() {
        let deps = deps("{deps, [{cowboy, \"2.9.0\"}]}.\n");
        assert_eq!(
            deps,
            [Dep {
                name: "cowboy".to_string(),
                requirement: Some("2.9.0".to_string()),
                source: DepSource::Registry,
                root: None,
            }]
        );
    }

    #[test]
    fn parse_deps_bare_atom_dep() {
        let deps = deps("{deps, [ranch]}.\n");
        assert_eq!(deps[0].name, "ranch");
        assert!(deps[0].requirement.is_none());
        assert_eq!(deps[0].source, DepSource::Registry);
    }

    #[test]
    fn parse_deps_git_with_tag() {
        let deps = deps("{deps, [{mylib, {git, \"https://x/y.git\", {tag, \"1.0.0\"}}}]}.\n");
        assert_eq!(
            deps[0].source,
            DepSource::Git {
                url: "https://x/y.git".to_string(),
                reference: Some("1.0.0".to_string()),
            }
        );
        assert!(deps[0].requirement.is_none());
    }

    #[test]
    fn parse_deps_git_default_branch() {
        // `{git, "url"}` with no ref tuple -> reference is None.
        let deps = deps("{deps, [{g, {git, \"https://x/y.git\"}}]}.\n");
        assert_eq!(
            deps[0].source,
            DepSource::Git {
                url: "https://x/y.git".to_string(),
                reference: None,
            }
        );
    }

    #[test]
    fn parse_deps_git_subdir_reports_the_repository() {
        let deps = deps(
            "{deps, [{s, {git_subdir, \"https://x/mono.git\", {branch, \"main\"}, \"apps/s\"}}]}.\n",
        );
        assert_eq!(
            deps[0].source,
            DepSource::Git {
                url: "https://x/mono.git".to_string(),
                reference: Some("main".to_string()),
            }
        );
    }

    #[test]
    fn parse_deps_hg_with_branch() {
        let deps = deps("{deps, [{h, {hg, \"https://x/hg\", {branch, \"stable\"}}}]}.\n");
        assert_eq!(
            deps[0].source,
            DepSource::Hg {
                url: "https://x/hg".to_string(),
                reference: Some("stable".to_string()),
            }
        );
    }

    #[test]
    fn parse_deps_path_dep() {
        let deps = deps("{deps, [{loc, {path, \"../loc\"}}]}.\n");
        assert_eq!(deps[0].source, DepSource::Path(PathBuf::from("../loc")));
    }

    #[test]
    fn parse_deps_source_without_a_url_or_path_is_unknown() {
        let deps =
            deps("{deps, [{a, {git}}, {b, {hg, 'url'}}, {c, {path}}, {d, {git_subdir, 42}}]}.\n");
        for (name, tag) in [
            ("a", "git"),
            ("b", "hg"),
            ("c", "path"),
            ("d", "git_subdir"),
        ] {
            assert_eq!(
                dep(&deps, name).source,
                DepSource::Unknown(tag.to_string()),
                "{name}"
            );
        }
    }

    #[test]
    fn parse_deps_keeps_utf8_text() {
        let deps = deps("{deps, [{p, {path, \"../caf\u{e9}\"}}, {'\u{e5}', \"1.0\"}]}.\n");
        assert_eq!(
            dep(&deps, "p").source,
            DepSource::Path(PathBuf::from("../caf\u{e9}"))
        );
        assert_eq!(dep(&deps, "\u{e5}").requirement.as_deref(), Some("1.0"));
    }

    /// `file:consult/1` decodes escape sequences in strings, so a version
    /// requirement spelled with an escape reads as its decoded text (OTP
    /// 29.1.2: `"1\x2E0"`, `"1\x{2E}0"` and `"1\0560"` all consult to `"1.0"`).
    #[test]
    fn parse_deps_decodes_string_escapes_in_requirements() {
        for spelling in ["1\\x2E0", "1\\x{2E}0", "1\\0560", "1.\\60"] {
            let deps = deps(&format!("{{deps, [{{cowboy, \"{spelling}\"}}]}}.\n"));
            assert_eq!(deps[0].requirement.as_deref(), Some("1.0"), "{spelling}");
        }
    }

    #[test]
    fn parse_deps_pkg_alias_is_registry_with_version() {
        // Verbose hex form: `{dep, {pkg, hex_name}, "1.0"}`.
        let deps = deps("{deps, [{dep, {pkg, hexname}, \"1.2.3\"}]}.\n");
        assert_eq!(deps[0].source, DepSource::Registry);
        assert_eq!(deps[0].requirement.as_deref(), Some("1.2.3"));
    }

    #[test]
    fn parse_deps_regex_constrained_vcs_has_no_requirement() {
        let deps = deps("{deps, [{r, \".*\", {git, \"https://x/r.git\", \"abc\"}}]}.\n");
        assert_eq!(
            deps[0].source,
            DepSource::Git {
                url: "https://x/r.git".to_string(),
                reference: Some("abc".to_string()),
            }
        );
        assert!(deps[0].requirement.is_none());
    }

    #[test]
    fn parse_deps_mixed_list() {
        let src = "{erl_opts, [debug_info, {d, 'TEST', 1}]}.\n\
                   {deps, [{cowboy, \"2.9.0\"}, ranch, \
                   {g, {git, \"https://x/y.git\", {tag, \"v1\"}}}, \
                   {p, {path, \"../p\"}}]}.\n\
                   {overrides, [#{key => <<\"bin\">>}, 1.5e3]}.\n";
        let deps = deps(src);
        assert_eq!(deps.len(), 4);
        assert_eq!(dep(&deps, "cowboy").requirement.as_deref(), Some("2.9.0"));
        assert_eq!(dep(&deps, "ranch").source, DepSource::Registry);
        assert_eq!(
            dep(&deps, "g").source,
            DepSource::Git {
                url: "https://x/y.git".to_string(),
                reference: Some("v1".to_string()),
            }
        );
        assert_eq!(
            dep(&deps, "p").source,
            DepSource::Path(PathBuf::from("../p"))
        );
    }

    #[test]
    fn parse_deps_empty_list() {
        assert!(deps("{deps, []}.\n").is_empty());
    }

    #[test]
    fn parse_deps_no_deps_term() {
        assert!(deps("{erl_opts, [debug_info]}.\n").is_empty());
    }

    #[test]
    fn parse_deps_ignores_commented_deps() {
        // A `%`-commented deps term must not be parsed.
        assert!(deps("% {deps, [{cowboy, \"2.9.0\"}]}.\n{erl_opts, []}.\n").is_empty());
    }
}
