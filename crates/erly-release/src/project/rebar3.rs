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
//!
//! ## Dependency extraction
//!
//! The `{deps, [...]}` term in the root `rebar.config` is parsed for direct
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

use super::error::{ProjectError, io_err};
use super::types::{App, BeamDir, BuildTool, Dep, DepSource, Project, SourceRoot};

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
        load_multi_app(root, &content)?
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
/// - `src_dir` is not readable (I/O error, graceful degradation; the caller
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
        deps: parse_deps(config_content),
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

fn load_multi_app(root: &Path, config_content: &str) -> Result<Project, ProjectError> {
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
        deps: parse_deps(config_content),
        source_roots,
        beam_dirs,
        gleam_artefact_dirs: Vec::new(),
    })
}

// -- dependency extraction ----------------------------------------------------

/// A minimally-typed Erlang term, enough to interpret a `{deps, [...]}` list.
///
/// rebar.config is a sequence of period-terminated Erlang terms. We tokenize
/// the whole file, parse the top-level terms, locate the `{deps, List}` tuple,
/// and interpret each list element. Numbers, binaries, maps, and other shapes
/// the deps list does not use are parsed as `Other` and ignored rather than
/// causing a failure; a `rebar.config` with an exotic but valid term must
/// not break dependency extraction.
#[derive(Debug, Clone, PartialEq)]
enum Term {
    Atom(String),
    /// A double-quoted Erlang string. (Erlang has no `~>`-style version
    /// operators; rebar3 uses plain pinned version strings.)
    Str(String),
    Tuple(Vec<Term>),
    List(Vec<Term>),
    /// Any token we tokenize but do not need to interpret (numbers, etc.).
    Other,
}

/// Parse the `{deps, [...]}` list from `rebar.config` content into `Dep`s.
///
/// Returns an empty vec when there is no `{deps, ...}` term, when it is an
/// empty list, or when every entry is malformed. A malformed individual entry
/// is skipped, not fatal: dependency extraction degrades to "the entries we
/// could read" rather than failing the whole detection (this crate's trust
/// model treats `rebar.config` as user-supplied-but-own input; detection never
/// panics or errors on odd content).
fn parse_deps(content: &str) -> Vec<Dep> {
    let tokens = tokenize(content);
    let terms = parse_top_level_terms(&tokens);

    for term in &terms {
        if let Term::Tuple(elems) = term
            && elems.len() == 2
            && matches!(&elems[0], Term::Atom(a) if a == "deps")
            && let Term::List(entries) = &elems[1]
        {
            return entries.iter().filter_map(dep_from_term).collect();
        }
    }
    Vec::new()
}

/// Interpret one element of the `deps` list as a [`Dep`].
fn dep_from_term(term: &Term) -> Option<Dep> {
    match term {
        // Bare atom dep: `ranch` -> latest hex release, no requirement.
        Term::Atom(name) => Some(Dep {
            name: name.clone(),
            requirement: None,
            source: DepSource::Registry,
            root: None,
        }),
        Term::Tuple(elems) => {
            let name = match elems.first()? {
                Term::Atom(a) => a.clone(),
                _ => return None,
            };
            // The shape after the name determines the source. rebar3 accepts:
            //   {name, "1.0"}                     hex, pinned version
            //   {name, {git|hg, "url"}}           vcs, default ref
            //   {name, {git|hg, "url", Ref}}      vcs, explicit ref
            //   {name, {path, "../p"}}            local path
            //   {name, {pkg, hex_name}, "1.0"}    hex under an alias
            //   {name, "vsn-regex", {git, ...}}   legacy regex-constrained vcs
            // We scan the remaining elements: the first string is the version
            // requirement (unless it is a vcs regex preceding a source tuple),
            // and the first recognised source tuple sets the source kind.
            let rest = &elems[1..];
            let (source, requirement) = classify_rebar_source(rest);
            Some(Dep {
                name,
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
    // Find a source tuple (git/hg/path) anywhere in the rest.
    let source_tuple = rest.iter().find_map(|t| match t {
        Term::Tuple(inner) => match inner.first() {
            Some(Term::Atom(tag)) if tag == "git" || tag == "git_subdir" => {
                Some(vcs_source(inner, /* hg */ false))
            }
            Some(Term::Atom(tag)) if tag == "hg" => Some(vcs_source(inner, /* hg */ true)),
            Some(Term::Atom(tag)) if tag == "path" => Some(path_source(inner)),
            // `{pkg, hex_name}` -- hex alias; treated as registry.
            Some(Term::Atom(tag)) if tag == "pkg" => Some(DepSource::Registry),
            Some(Term::Atom(tag)) => Some(DepSource::Unknown(tag.clone())),
            _ => None,
        },
        _ => None,
    });

    match source_tuple {
        // VCS / path / unknown-tagged source: no plain version requirement
        // (the version, if any, is the regex string rebar3 ignores).
        Some(source @ (DepSource::Git { .. } | DepSource::Hg { .. } | DepSource::Path(_))) => {
            (source, None)
        }
        // pkg/unknown source tuple may still pair with a pinned version string.
        Some(source) => (source, first_string(rest)),
        // No source tuple: a pinned hex version, e.g. `{cowboy, "2.9.0"}`.
        None => (DepSource::Registry, first_string(rest)),
    }
}

/// Build a [`DepSource::Git`] / [`DepSource::Hg`] from a `{git|hg, "url", Ref}`
/// inner tuple.
fn vcs_source(inner: &[Term], hg: bool) -> DepSource {
    let url = inner.get(1).and_then(as_string).unwrap_or_default();
    let reference = inner.get(2).and_then(ref_string);
    if hg {
        DepSource::Hg { url, reference }
    } else {
        DepSource::Git { url, reference }
    }
}

/// Build a [`DepSource::Path`] from a `{path, "../p"}` inner tuple.
fn path_source(inner: &[Term]) -> DepSource {
    let p = inner.get(1).and_then(as_string).unwrap_or_default();
    DepSource::Path(PathBuf::from(p))
}

/// Extract the ref string from a rebar3 vcs ref term.
///
/// rebar3 spells the ref as `{tag, "1.0"}`, `{branch, "main"}`, `{ref, "sha"}`,
/// or a bare `"sha"` string. We return the inner string for the tuple forms
/// and the string itself for the bare form.
fn ref_string(term: &Term) -> Option<String> {
    match term {
        Term::Str(s) => Some(s.clone()),
        Term::Tuple(inner) => inner.get(1).and_then(as_string),
        _ => None,
    }
}

/// The first `Term::Str` in a slice, as an owned `String`.
fn first_string(terms: &[Term]) -> Option<String> {
    terms.iter().find_map(as_string)
}

fn as_string(term: &Term) -> Option<String> {
    match term {
        Term::Str(s) => Some(s.clone()),
        _ => None,
    }
}

// -- Erlang term tokenizer / parser (deps-list subset) ------------------------

#[derive(Debug, Clone, PartialEq)]
enum Token {
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Dot,
    Atom(String),
    Str(String),
    /// A token we do not need to interpret (number, operator, `=>`, etc.).
    Other,
}

/// Tokenize `rebar.config` content. Erlang line comments (`% ...`) and string
/// contents are handled so a `%` or brace inside a string does not confuse the
/// structural scan.
fn tokenize(content: &str) -> Vec<Token> {
    let bytes = content.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b'%' => {
                // Line comment: skip to end of line.
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'{' => {
                tokens.push(Token::LBrace);
                i += 1;
            }
            b'}' => {
                tokens.push(Token::RBrace);
                i += 1;
            }
            b'[' => {
                tokens.push(Token::LBracket);
                i += 1;
            }
            b']' => {
                tokens.push(Token::RBracket);
                i += 1;
            }
            b',' => {
                tokens.push(Token::Comma);
                i += 1;
            }
            b'.' => {
                // A `.` terminates a top-level term. Embedded dots in floats
                // are rare in rebar.config and parse as Other tokens via the
                // numeric branch; a bare `.` here is a term terminator.
                tokens.push(Token::Dot);
                i += 1;
            }
            b'"' => {
                let (s, next) = lex_string(bytes, i + 1);
                tokens.push(Token::Str(s));
                i = next;
            }
            b'\'' => {
                // Quoted atom.
                let (s, next) = lex_quoted_atom(bytes, i + 1);
                tokens.push(Token::Atom(s));
                i = next;
            }
            c if c.is_ascii_whitespace() => {
                i += 1;
            }
            c if c == b'_' || c.is_ascii_alphabetic() => {
                let start = i;
                while i < bytes.len()
                    && (bytes[i] == b'_' || bytes[i] == b'@' || bytes[i].is_ascii_alphanumeric())
                {
                    i += 1;
                }
                let word = &content[start..i];
                // A leading lowercase letter is an unquoted atom; a leading
                // uppercase letter or `_` is a variable -- irrelevant to deps,
                // so it becomes `Other`.
                if word
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_ascii_lowercase())
                {
                    tokens.push(Token::Atom(word.to_string()));
                } else {
                    tokens.push(Token::Other);
                }
            }
            _ => {
                // Numbers, operators, `=>`, `|`, etc. -- nothing here needs
                // interpreting, but a run of such bytes is ONE opaque token,
                // not one per byte. `parse_seq` pushes a `Term::Other` per
                // token, so emitting per-byte turned `{a, 12}` into a
                // three-element tuple and `{a, =>}` into a four-element one.
                while i < bytes.len() && is_opaque_byte(bytes[i]) {
                    i += 1;
                }
                tokens.push(Token::Other);
            }
        }
    }
    tokens
}

/// Whether `c` falls through every structural arm of [`tokenize`]'s
/// dispatch and so belongs to an opaque run.
///
/// Kept next to `tokenize` because it has to agree with that `match`
/// exactly: any byte listed here that also has its own arm would let a
/// run swallow a delimiter.
fn is_opaque_byte(c: u8) -> bool {
    !matches!(
        c,
        b'%' | b'{' | b'}' | b'[' | b']' | b',' | b'.' | b'"' | b'\'' | b'_'
    ) && !c.is_ascii_whitespace()
        && !c.is_ascii_alphabetic()
}

/// Lex a double-quoted string starting just after the opening quote.
/// Returns the unescaped content and the index just past the closing quote.
fn lex_string(bytes: &[u8], mut i: usize) -> (String, usize) {
    let mut out = String::new();
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => {
                // Preserve the escaped character verbatim (URLs / refs do not
                // need Erlang escape interpretation for our purposes).
                out.push(bytes[i + 1] as char);
                i += 2;
            }
            b'"' => {
                i += 1;
                break;
            }
            other => {
                out.push(other as char);
                i += 1;
            }
        }
    }
    (out, i)
}

/// Lex a single-quoted atom starting just after the opening quote.
fn lex_quoted_atom(bytes: &[u8], mut i: usize) -> (String, usize) {
    let mut out = String::new();
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => {
                out.push(bytes[i + 1] as char);
                i += 2;
            }
            b'\'' => {
                i += 1;
                break;
            }
            other => {
                out.push(other as char);
                i += 1;
            }
        }
    }
    (out, i)
}

/// Parse the token stream into top-level terms (one per `.`-terminated term).
fn parse_top_level_terms(tokens: &[Token]) -> Vec<Term> {
    let mut terms = Vec::new();
    let mut pos = 0;
    while pos < tokens.len() {
        if tokens[pos] == Token::Dot {
            pos += 1;
            continue;
        }
        match parse_term(tokens, pos) {
            Some((term, next)) => {
                terms.push(term);
                pos = next;
            }
            None => pos += 1,
        }
    }
    terms
}

/// Parse a single term beginning at `pos`. Returns the term and the index of
/// the next unconsumed token.
fn parse_term(tokens: &[Token], pos: usize) -> Option<(Term, usize)> {
    match tokens.get(pos)? {
        Token::LBrace => {
            parse_seq(tokens, pos + 1, Token::RBrace).map(|(v, n)| (Term::Tuple(v), n))
        }
        Token::LBracket => {
            parse_seq(tokens, pos + 1, Token::RBracket).map(|(v, n)| (Term::List(v), n))
        }
        Token::Atom(a) => Some((Term::Atom(a.clone()), pos + 1)),
        Token::Str(s) => Some((Term::Str(s.clone()), pos + 1)),
        Token::Other => Some((Term::Other, pos + 1)),
        // A stray closing delimiter / comma / dot is not the start of a term.
        _ => None,
    }
}

/// Parse a comma-separated sequence of terms until `close` is seen.
/// `pos` points just past the opening delimiter; returns the elements and the
/// index just past `close`.
fn parse_seq(tokens: &[Token], mut pos: usize, close: Token) -> Option<(Vec<Term>, usize)> {
    let mut elems = Vec::new();
    loop {
        match tokens.get(pos) {
            None => return Some((elems, pos)), // unterminated -- take what we have
            Some(t) if *t == close => return Some((elems, pos + 1)),
            Some(Token::Comma) => {
                pos += 1;
            }
            Some(_) => {
                let (term, next) = parse_term(tokens, pos)?;
                elems.push(term);
                pos = next;
            }
        }
    }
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

    // parse_deps (rebar.config) -----------------------------------------------

    fn dep(deps: &[Dep], name: &str) -> Dep {
        deps.iter()
            .find(|d| d.name == name)
            .cloned()
            .expect("dep present in list")
    }

    #[test]
    fn parse_deps_pinned_hex_version() {
        let deps = parse_deps("{deps, [{cowboy, \"2.9.0\"}]}.\n");
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].name, "cowboy");
        assert_eq!(deps[0].requirement.as_deref(), Some("2.9.0"));
        assert_eq!(deps[0].source, DepSource::Registry);
    }

    #[test]
    fn parse_deps_bare_atom_dep() {
        let deps = parse_deps("{deps, [ranch]}.\n");
        assert_eq!(deps[0].name, "ranch");
        assert!(deps[0].requirement.is_none());
        assert_eq!(deps[0].source, DepSource::Registry);
    }

    #[test]
    fn parse_deps_git_with_tag() {
        let deps = parse_deps("{deps, [{mylib, {git, \"https://x/y.git\", {tag, \"1.0.0\"}}}]}.\n");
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
        let deps = parse_deps("{deps, [{g, {git, \"https://x/y.git\"}}]}.\n");
        assert_eq!(
            deps[0].source,
            DepSource::Git {
                url: "https://x/y.git".to_string(),
                reference: None,
            }
        );
    }

    #[test]
    fn parse_deps_hg_with_branch() {
        let deps = parse_deps("{deps, [{h, {hg, \"https://x/hg\", {branch, \"stable\"}}}]}.\n");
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
        let deps = parse_deps("{deps, [{loc, {path, \"../loc\"}}]}.\n");
        assert_eq!(deps[0].source, DepSource::Path(PathBuf::from("../loc")));
    }

    #[test]
    fn parse_deps_pkg_alias_is_registry_with_version() {
        // Verbose hex form: `{dep, {pkg, hex_name}, "1.0"}`.
        let deps = parse_deps("{deps, [{dep, {pkg, hexname}, \"1.2.3\"}]}.\n");
        assert_eq!(deps[0].source, DepSource::Registry);
        assert_eq!(deps[0].requirement.as_deref(), Some("1.2.3"));
    }

    #[test]
    fn parse_deps_mixed_list() {
        let src = "{erl_opts, [debug_info]}.\n\
                   {deps, [{cowboy, \"2.9.0\"}, ranch, \
                   {g, {git, \"https://x/y.git\", {tag, \"v1\"}}}, \
                   {p, {path, \"../p\"}}]}.\n";
        let deps = parse_deps(src);
        assert_eq!(deps.len(), 4);
        assert_eq!(dep(&deps, "cowboy").requirement.as_deref(), Some("2.9.0"));
        assert_eq!(dep(&deps, "ranch").source, DepSource::Registry);
        assert!(matches!(dep(&deps, "g").source, DepSource::Git { .. }));
        assert_eq!(
            dep(&deps, "p").source,
            DepSource::Path(PathBuf::from("../p"))
        );
    }

    #[test]
    fn parse_deps_empty_list() {
        assert!(parse_deps("{deps, []}.\n").is_empty());
    }

    #[test]
    fn parse_deps_no_deps_term() {
        assert!(parse_deps("{erl_opts, [debug_info]}.\n").is_empty());
    }

    #[test]
    fn parse_deps_ignores_commented_deps() {
        // A `%`-commented deps term must not be parsed.
        let deps = parse_deps("% {deps, [{cowboy, \"2.9.0\"}]}.\n{erl_opts, []}.\n");
        assert!(deps.is_empty());
    }

    #[test]
    fn tokenize_coalesces_opaque_byte_runs() {
        // A run of uninterpreted bytes is one `Token::Other`, not one per
        // byte. `parse_seq` pushes a `Term::Other` per token, so per-byte
        // tokens inflated the arity of any tuple or list holding a
        // multi-digit number or a multi-character operator.
        assert_eq!(
            tokenize("{a, 123}."),
            vec![
                Token::LBrace,
                Token::Atom("a".to_string()),
                Token::Comma,
                Token::Other,
                Token::RBrace,
                Token::Dot,
            ]
        );

        // A run stops at every byte the dispatch handles itself.
        assert_eq!(
            tokenize("12 34,56"),
            vec![Token::Other, Token::Other, Token::Comma, Token::Other]
        );

        // A digit-led run must not swallow the atom that follows it.
        assert_eq!(
            tokenize("1foo"),
            vec![Token::Other, Token::Atom("foo".to_string())]
        );
    }
}
