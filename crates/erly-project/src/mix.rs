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

use std::path::{Path, PathBuf};

use crate::error::{ProjectError, io_err};
use crate::types::{App, BeamDir, BuildTool, Dep, DepSource, Project, SourceRoot};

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
        deps: parse_deps(content),
        source_roots,
        beam_dirs: vec![BeamDir {
            path: root
                .join("_build")
                .join("dev")
                .join("lib")
                .join(&name)
                .join("ebin"),
            app: name,
        }],
        gleam_artefact_dirs: Vec::new(),
    })
}

fn load_umbrella(root: &Path) -> Result<Project, ProjectError> {
    let apps_dir = root.join("apps");

    // Attempt to read the root mix.exs for the umbrella project name and its
    // shared deps. Fallback to dir name; errors on non-UTF-8 directory name.
    let mix_exs = root.join("mix.exs");
    let root_content: Option<String> = if mix_exs.is_file() {
        Some(std::fs::read_to_string(&mix_exs).map_err(|e| io_err(mix_exs.clone(), e))?)
    } else {
        None
    };
    let umbrella_name: String = match &root_content {
        // Umbrella mix.exs rarely declares `app:` (it's not an OTP app), so
        // fall back to directory name.
        Some(content) => sniff_app_name(content)
            .or_else(|| dir_name_str(root))
            .ok_or_else(|| ProjectError::MixAppNameUnknown {
                root: root.to_path_buf(),
            })?,
        None => dir_name_str(root).ok_or_else(|| ProjectError::MixAppNameUnknown {
            root: root.to_path_buf(),
        })?,
    };
    // Umbrella deps are the shared deps declared in the umbrella root
    // mix.exs. Per-app deps live in each `apps/<app>/mix.exs` and are an
    // engineering-bounded deferral (see scope doc): Mix merges them per app,
    // and modelling that merge statically is the same shape as the rebar3
    // per-app deferral.
    let umbrella_deps = root_content.as_deref().map(parse_deps).unwrap_or_default();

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
                app: child_name,
            });
        }
    }

    Ok(Project {
        name: umbrella_name,
        root: root.to_path_buf(),
        build_tool: BuildTool::Mix,
        apps,
        deps: umbrella_deps,
        source_roots,
        beam_dirs,
        gleam_artefact_dirs: Vec::new(),
    })
}

// -- dependency extraction ----------------------------------------------------

/// Parse the dependency list returned by the `deps/0` function in `mix.exs`.
///
/// Mix convention places dependencies in a private (or public) zero-arity
/// `deps` function returning a list of dep tuples, referenced from
/// `project/0` as `deps: deps()`. We locate the `def deps` / `defp deps`
/// function body (keyword-balanced `do ... end`), extract its outer list, and
/// interpret each entry.
///
/// Returns an empty vec when no `deps` function is found, when its list is
/// empty, or when an entry cannot be interpreted (individual malformed entries
/// are skipped, not fatal -- detection never errors on odd `mix.exs` content).
///
/// This is a structural string scan, not full Elixir evaluation. A `deps`
/// list built dynamically (comprehensions, conditionals, `++`) is the
/// documented limitation; the literal-list form covers the auto-generated and
/// hand-edited common case.
fn parse_deps(content: &str) -> Vec<Dep> {
    let Some(body) = deps_function_body(content) else {
        return Vec::new();
    };
    let Some(list) = outer_bracket_list(body) else {
        return Vec::new();
    };
    split_top_level(list, b'[', b']')
        .iter()
        .filter_map(|entry| dep_from_entry(entry.trim()))
        .collect()
}

/// Extract the body of the `def deps` / `defp deps` function: the text between
/// its `do` and the matching `end`, using keyword-balanced depth tracking so a
/// nested `do ... end` (unusual in a deps function but possible) is handled.
///
/// Matches `deps` followed by `do` (block form). The `deps(), do: [...]`
/// inline-keyword form is also handled by falling back to the first `[...]`
/// after a `deps` token when no `do`-block is found.
fn deps_function_body(content: &str) -> Option<&str> {
    // Find a `def deps` or `defp deps` definition. The function name is the
    // contiguous token `deps` directly preceded by `def ` or `defp `.
    let def_idx = find_deps_def(content)?;
    let after = &content[def_idx..];

    // Block form: `... do <body> end`. Find the `do` that opens the block.
    if let Some(do_off) = find_block_do(after) {
        let body_start = do_off + 2; // past "do"
        let body = &after[body_start..];
        let end = matching_end(body)?;
        return Some(&body[..end]);
    }

    // Inline-keyword form: `defp deps, do: [ ... ]`. Take the rest of the
    // definition line region; the bracket extractor handles the list.
    Some(after)
}

/// Find the byte offset of the `deps` function-name token in a `def`/`defp`
/// definition. Returns the offset of the `d` in `deps`.
fn find_deps_def(content: &str) -> Option<usize> {
    let bytes = content.as_bytes();
    let mut search_from = 0;
    while let Some(rel) = content[search_from..].find("deps") {
        let idx = search_from + rel;
        // `deps` must be a standalone token: the preceding non-space run is
        // `def` or `defp`, and the following char is not an identifier char.
        let next_ok = content[idx + 4..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric() && c != '_');
        if next_ok && preceded_by_def(bytes, idx) {
            return Some(idx);
        }
        search_from = idx + 4;
    }
    None
}

/// True when the token at `idx` is immediately preceded (modulo spaces) by the
/// `def` or `defp` keyword.
fn preceded_by_def(bytes: &[u8], idx: usize) -> bool {
    let mut j = idx;
    // Skip spaces / tabs back to the previous token.
    while j > 0 && (bytes[j - 1] == b' ' || bytes[j - 1] == b'\t') {
        j -= 1;
    }
    // j now sits just past the previous token. Check for `defp` then `def`.
    let prefix = &bytes[..j];
    prefix.ends_with(b"defp") || (prefix.ends_with(b"def") && !prefix.ends_with(b"defp"))
}

/// Find the offset of the block-opening `do` keyword in `s` (a standalone
/// `do` token), or `None` if the definition uses the inline `do:` keyword
/// form or no `do` is present before the first list bracket.
fn find_block_do(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 2 <= bytes.len() {
        if bytes[i] == b'd' && bytes[i + 1] == b'o' {
            let before_ok = i == 0 || bytes[i - 1] == b' ' || bytes[i - 1] == b'\t';
            let after = bytes.get(i + 2).copied();
            // Standalone `do` (block form): followed by whitespace / newline.
            // `do:` (inline keyword) is followed by `:` -- not a block opener.
            let after_block = matches!(after, None | Some(b' ' | b'\t' | b'\n' | b'\r'));
            if before_ok && after_block {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// Given text starting just after a block-opening `do`, return the byte length
/// up to the matching `end`, tracking nested `do`/`fn ... end` blocks.
fn matching_end(s: &str) -> Option<usize> {
    let mut depth: usize = 0;
    let words = WordScan::new(s);
    for (start, word) in words {
        match word {
            "do" | "fn" => depth += 1,
            "end" if depth == 0 => return Some(start),
            "end" => depth -= 1,
            _ => {}
        }
    }
    None
}

/// Extract the first top-level `[ ... ]` list from `s`, returning its inner
/// content (without the surrounding brackets). String contents are respected
/// so a `[` inside a string does not open a spurious list.
fn outer_bracket_list(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => i = skip_string(bytes, i + 1),
            b'[' => {
                let inner_start = i + 1;
                let end = matching_bracket(bytes, inner_start)?;
                return Some(&s[inner_start..end]);
            }
            _ => i += 1,
        }
    }
    None
}

/// Find the index of the `]` matching the `[` whose inner content starts at
/// `start`, honouring nested brackets / braces and string literals.
fn matching_bracket(bytes: &[u8], start: usize) -> Option<usize> {
    let mut depth: usize = 0;
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => i = skip_string(bytes, i + 1),
            b'[' | b'{' => {
                depth += 1;
                i += 1;
            }
            b']' if depth == 0 => return Some(i),
            b']' | b'}' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// Interpret one entry of the Mix deps list as a [`Dep`].
fn dep_from_entry(entry: &str) -> Option<Dep> {
    // Bare atom: `:ranch`.
    if let Some(rest) = entry.strip_prefix(':') {
        let name = take_atom(rest)?;
        return Some(Dep {
            name,
            requirement: None,
            source: DepSource::Registry,
            root: None,
        });
    }

    // Tuple: `{:name, ...}`.
    let inner = entry.strip_prefix('{')?.strip_suffix('}')?;
    let parts = split_top_level(inner, b'{', b'}');
    let first = parts.first()?.trim();
    let name = take_atom(first.strip_prefix(':')?)?;

    let mut requirement = None;
    let mut source = DepSource::Registry;
    let mut git_url: Option<String> = None;
    let mut git_ref: Option<String> = None;
    let mut hg_url: Option<String> = None;
    let mut hg_ref: Option<String> = None;

    for part in &parts[1..] {
        let part = part.trim();
        // A bare quoted string is the version requirement.
        if let Some(req) = string_literal(part) {
            requirement = Some(req);
            continue;
        }
        // Keyword option `key: value`.
        if let Some((key, value)) = split_keyword(part) {
            match key {
                "path" => {
                    if let Some(p) = string_literal(value) {
                        source = DepSource::Path(PathBuf::from(p));
                    }
                }
                "github" => {
                    if let Some(slug) = string_literal(value) {
                        git_url = Some(slug);
                    }
                }
                "git" => {
                    if let Some(url) = string_literal(value) {
                        git_url = Some(url);
                    }
                }
                "hg" => {
                    if let Some(url) = string_literal(value) {
                        hg_url = Some(url);
                    }
                }
                "tag" | "branch" | "ref" => {
                    if let Some(r) = string_literal(value) {
                        // The ref attaches to whichever vcs source is present;
                        // record it and resolve after the loop.
                        git_ref = git_ref.or_else(|| Some(r.clone()));
                        hg_ref = hg_ref.or(Some(r));
                    }
                }
                // `only:`, `runtime:`, `optional:`, `override:`, etc. -- not
                // part of declared source/requirement shape.
                _ => {}
            }
        }
    }

    // Resolve vcs sources (git takes precedence over hg if both somehow
    // appear; they never co-occur in valid Mix deps).
    if let Some(url) = git_url {
        source = DepSource::Git {
            url,
            reference: git_ref,
        };
        requirement = None;
    } else if let Some(url) = hg_url {
        source = DepSource::Hg {
            url,
            reference: hg_ref,
        };
        requirement = None;
    } else if matches!(source, DepSource::Path(_)) {
        requirement = None;
    }

    Some(Dep {
        name,
        requirement,
        source,
        root: None,
    })
}

/// Take the leading atom-name characters (`[A-Za-z0-9_]`, plus trailing `?`/`!`
/// and `@` for node-style atoms) from `s`.
fn take_atom(s: &str) -> Option<String> {
    // Quoted atom: `:"my-dep"`.
    if let Some(rest) = s.strip_prefix('"') {
        let end = rest.find('"')?;
        let name = &rest[..end];
        return (!name.is_empty()).then(|| name.to_string());
    }
    let name: String = s
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '@')
        .collect();
    (!name.is_empty()).then_some(name)
}

/// Parse a `key: value` keyword pair, returning `(key, value)` trimmed.
/// Only matches the Elixir `key: value` form (atom key without a leading `:`).
fn split_keyword(part: &str) -> Option<(&str, &str)> {
    let colon = part.find(':')?;
    let key = part[..colon].trim();
    let value = part[colon + 1..].trim();
    let key_ok = !key.is_empty() && key.chars().all(|c| c.is_alphanumeric() || c == '_');
    (key_ok).then_some((key, value))
}

/// Extract the content of a leading double-quoted string literal in `s`,
/// returning `None` if `s` does not begin with a `"`.
fn string_literal(s: &str) -> Option<String> {
    let rest = s.trim().strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Split `s` on top-level commas, ignoring commas nested inside `[]` / `{}`
/// pairs and string literals. `open` / `close` are the bracket pair the caller
/// is already inside (so a nested same-kind pair increments depth correctly).
fn split_top_level(s: &str, open: u8, close: u8) -> Vec<String> {
    let bytes = s.as_bytes();
    let mut parts = Vec::new();
    let mut depth: usize = 0;
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'"' {
            i = skip_string(bytes, i + 1);
            continue;
        }
        if c == open || c == b'[' || c == b'{' {
            depth += 1;
        } else if c == close || c == b']' || c == b'}' {
            depth = depth.saturating_sub(1);
        } else if c == b',' && depth == 0 {
            parts.push(s[start..i].to_string());
            start = i + 1;
        }
        i += 1;
    }
    if start <= s.len() {
        let tail = s[start..].trim();
        if !tail.is_empty() {
            parts.push(s[start..].to_string());
        }
    }
    parts
}

/// Return the index just past the closing `"` of a string whose content starts
/// at `i`, honouring `\"` escapes.
fn skip_string(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    i
}

/// Iterator over identifier words in a string with their start offsets, used
/// for keyword-balanced `do`/`end` scanning. Words are maximal runs of
/// `[A-Za-z0-9_]`; everything else (including string contents) is skipped, but
/// string literals are stepped over so an `end` inside a string is not counted.
struct WordScan<'a> {
    bytes: &'a [u8],
    src: &'a str,
    i: usize,
}

impl<'a> WordScan<'a> {
    fn new(src: &'a str) -> Self {
        WordScan {
            bytes: src.as_bytes(),
            src,
            i: 0,
        }
    }
}

impl<'a> Iterator for WordScan<'a> {
    type Item = (usize, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        while self.i < self.bytes.len() {
            let c = self.bytes[self.i];
            if c == b'"' {
                self.i = skip_string(self.bytes, self.i + 1);
                continue;
            }
            if c.is_ascii_alphanumeric() || c == b'_' {
                let start = self.i;
                while self.i < self.bytes.len()
                    && (self.bytes[self.i].is_ascii_alphanumeric() || self.bytes[self.i] == b'_')
                {
                    self.i += 1;
                }
                return Some((start, &self.src[start..self.i]));
            }
            self.i += 1;
        }
        None
    }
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

    // parse_deps (mix.exs) -----------------------------------------------------

    /// Wrap a deps list in a minimal `defp deps do ... end` so the function
    /// locator and body extractor are exercised end to end.
    fn deps_src(list: &str) -> String {
        format!("defp deps do\n    {list}\n  end\n")
    }

    fn dep(deps: &[Dep], name: &str) -> Dep {
        deps.iter()
            .find(|d| d.name == name)
            .cloned()
            .expect("dep present in list")
    }

    #[test]
    fn parse_deps_version_requirement() {
        let deps = parse_deps(&deps_src("[{:phoenix, \"~> 1.7\"}]"));
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].name, "phoenix");
        assert_eq!(deps[0].requirement.as_deref(), Some("~> 1.7"));
        assert_eq!(deps[0].source, DepSource::Registry);
    }

    #[test]
    fn parse_deps_requirement_with_options_ignored() {
        // `only: :prod` is an option, not part of the declared source/version.
        let deps = parse_deps(&deps_src("[{:plug_cowboy, \"~> 2.5\", only: :prod}]"));
        assert_eq!(deps[0].requirement.as_deref(), Some("~> 2.5"));
        assert_eq!(deps[0].source, DepSource::Registry);
    }

    #[test]
    fn parse_deps_path_dep() {
        let deps = parse_deps(&deps_src("[{:my_lib, path: \"../my_lib\"}]"));
        assert_eq!(deps[0].source, DepSource::Path(PathBuf::from("../my_lib")));
        assert!(deps[0].requirement.is_none());
    }

    #[test]
    fn parse_deps_github_shorthand() {
        let deps = parse_deps(&deps_src("[{:gitdep, github: \"example/gitdep\"}]"));
        assert_eq!(
            deps[0].source,
            DepSource::Git {
                url: "example/gitdep".to_string(),
                reference: None,
            }
        );
    }

    #[test]
    fn parse_deps_git_with_tag() {
        let deps = parse_deps(&deps_src(
            "[{:g, git: \"https://x/y.git\", tag: \"v1.2.3\"}]",
        ));
        assert_eq!(
            deps[0].source,
            DepSource::Git {
                url: "https://x/y.git".to_string(),
                reference: Some("v1.2.3".to_string()),
            }
        );
    }

    #[test]
    fn parse_deps_bare_atom() {
        let deps = parse_deps(&deps_src("[:ranch]"));
        assert_eq!(deps[0].name, "ranch");
        assert!(deps[0].requirement.is_none());
        assert_eq!(deps[0].source, DepSource::Registry);
    }

    #[test]
    fn parse_deps_and_requirement_string_with_and() {
        // A version requirement may contain the word "and"; it must be kept
        // whole, not split.
        let deps = parse_deps(&deps_src("[{:jason, \">= 1.0.0 and < 2.0.0\"}]"));
        assert_eq!(deps[0].requirement.as_deref(), Some(">= 1.0.0 and < 2.0.0"));
    }

    #[test]
    fn parse_deps_mixed_list() {
        let list = "[\n      {:phoenix, \"~> 1.7\"},\n      \
                    {:my_lib, path: \"../my_lib\"},\n      \
                    {:gitdep, github: \"example/gitdep\"},\n      \
                    :ranch,\n    ]";
        let deps = parse_deps(&deps_src(list));
        assert_eq!(deps.len(), 4);
        assert_eq!(dep(&deps, "phoenix").requirement.as_deref(), Some("~> 1.7"));
        assert_eq!(
            dep(&deps, "my_lib").source,
            DepSource::Path(PathBuf::from("../my_lib"))
        );
        assert!(matches!(dep(&deps, "gitdep").source, DepSource::Git { .. }));
        assert_eq!(dep(&deps, "ranch").source, DepSource::Registry);
    }

    #[test]
    fn parse_deps_inline_keyword_form() {
        // `defp deps, do: [...]` (inline-keyword form, no do-block).
        let deps = parse_deps("defp deps, do: [{:phoenix, \"~> 1.7\"}]\n");
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].name, "phoenix");
    }

    #[test]
    fn parse_deps_public_def_deps() {
        // `def deps` (public) is also recognised.
        let deps = parse_deps("def deps do\n    [{:phoenix, \"~> 1.7\"}]\n  end\n");
        assert_eq!(deps.len(), 1);
    }

    #[test]
    fn parse_deps_empty_when_no_deps_function() {
        let src = "defmodule X.MixProject do\n  def project, do: [app: :x]\nend\n";
        assert!(parse_deps(src).is_empty());
    }

    #[test]
    fn parse_deps_empty_list() {
        assert!(parse_deps(&deps_src("[]")).is_empty());
    }

    #[test]
    fn parse_deps_quoted_atom_name() {
        // `:"my-dep"` hyphenated quoted atom.
        let deps = parse_deps(&deps_src("[{:\"my-dep\", \"~> 1.0\"}]"));
        assert_eq!(deps[0].name, "my-dep");
    }
}
