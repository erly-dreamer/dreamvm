//! Mix project detection (`mix.exs`).
//!
//! Recognises single-app and umbrella Mix projects. Does not invoke Mix or
//! Elixir; discovery is the filesystem plus a static scan of `mix.exs`.
//!
//! ## Source and BEAM dirs
//!
//! Single-app:
//!   source roots = the literal `elixirc_paths` and `erlc_paths`, else
//!                  `lib` (plus `src` when present)
//!   beam dirs    = `["_build/dev/lib/<app>/ebin"]`
//!
//! Umbrella:
//!   source roots = each child app's, read from its own `mix.exs`
//!   beam dirs    = one `BeamDir` per child app, named
//!                  `_build/dev/lib/<child dir>/ebin`; the child directory
//!                  name is the child app name, as in Mix.

use std::path::{Path, PathBuf};

use super::error::{ProjectError, io_err, metadata_or_none};
use super::types::{App, BeamDir, BuildTool, Dep, DepSource, Project, SourceRoot};

/// Detect a Mix project at `root`.
///
/// Returns `Ok(Some(project))` when `mix.exs` is present.
/// Returns `Ok(None)` when `mix.exs` is absent (not a Mix project).
/// Returns `Err(_)` when `mix.exs` is present but cannot be read, or when an
/// umbrella child declares an `app:` other than its directory name.
///
/// # What the scan reads
///
/// Mix evaluates `mix.exs` and calls `project/0` on the module that declares
/// `use Mix.Project`. The scan drops comments and reads the literal keyword
/// list that module's zero-arity `def project` returns, taking these keys
/// from it:
///
/// - `app:` - an atom literal (`:my_app` or `:"my-app"`) names the project.
///   A quoted atom reads only the `\"` and `\\` escapes; any other escape
///   is not statically readable and the directory name is used instead.
///   Without an `app:` key, the directory name does.
/// - `apps_path:` - any value other than `nil` makes the project an
///   umbrella, as Mix's `umbrella?/1` does. A string literal names the
///   directory holding the child apps; any other value falls back to `apps`.
/// - `apps:` - a literal list of atoms selects the umbrella's child apps.
///   Without one, every subdirectory of the apps directory that contains a
///   `mix.exs` is a child app, as in Mix. Each child app is named after
///   its directory; a child whose literal `app:` names another app is a
///   [`ProjectError::MixUmbrellaAppMismatch`], as Mix refuses to load it.
/// - `elixirc_paths:` and `erlc_paths:` - literal lists of strings name the
///   app's source roots. Without them, `lib` is one, and so is `src` when
///   that directory exists (Mix's defaults).
/// - `deps:` - a literal list, or a call to a zero-arity function defined in
///   the same file (`deps: deps()`), whose body contributes the list
///   literal it starts with.
///
/// A value the scan cannot read statically (a module attribute, a function
/// call with arguments, string interpolation, a sigil, list concatenation)
/// counts as absent. When `mix.exs` has no literal `project/0` keyword list
/// at all, an `apps/` directory marks an umbrella and a zero-arity `deps`
/// function supplies the dependency list.
pub fn detect_mix(root: &Path) -> Result<Option<Project>, ProjectError> {
    let mix_exs = root.join("mix.exs");
    let Some(meta) = metadata_or_none(&mix_exs)? else {
        return Ok(None);
    };
    if !meta.is_file() {
        // A deliberate non-file (e.g. a directory named mix.exs) is not
        // a Mix project.
        return Ok(None);
    }

    let content = std::fs::read_to_string(&mix_exs).map_err(|e| io_err(mix_exs.clone(), e))?;
    let code = strip_comments(&content);
    let module = project_module(&code);
    let keywords = project_keywords(module);

    let project = match umbrella(root, keywords.as_deref()) {
        Some(umbrella) => load_umbrella(root, module, keywords.as_deref(), &umbrella)?,
        None => load_single_app(root, module, keywords.as_deref())?,
    };

    Ok(Some(project))
}

// -- project configuration ----------------------------------------------------

/// One `key: value` entry of a literal keyword list, both sides trimmed.
type Keyword<'a> = (&'a str, &'a str);

/// The value of the first `key` entry, as Elixir's `Keyword.get/2` reads it.
fn keyword<'a>(keywords: &[Keyword<'a>], key: &str) -> Option<&'a str> {
    keywords.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

/// The body of the module that declares `use Mix.Project`, the module whose
/// `project/0` Mix calls, so helper modules elsewhere in `mix.exs` are not
/// read. The whole of `code` when no module declares it.
fn project_module(code: &str) -> &str {
    let mut previous = "";
    for (start, word) in WordScan::new(code) {
        let after_defmodule = previous == "defmodule";
        previous = word;
        if let Some(body) = after_defmodule
            .then(|| block_body(&code[start..]))
            .flatten()
            .filter(|body| uses_mix_project(body))
        {
            return body;
        }
    }
    code
}

/// The text between the first block-opening `do` in `s` and its matching
/// `end`. Returns `None` when the definition uses `, do:` inline syntax instead
/// of a `do ... end` block so it cannot steal a following module's body.
fn block_body(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    let (start, _) = WordScan::new(s).find(|&(start, word)| {
        let is_atom = start > 0 && bytes[start - 1] == b':';
        !is_atom && word == "do"
    })?;
    if bytes.get(start + 2) == Some(&b':') {
        return None;
    }
    let body = &s[start + 2..];
    Some(&body[..matching_end(body)?])
}

/// Whether `s` contains `use Mix.Project`.
fn uses_mix_project(s: &str) -> bool {
    WordScan::new(s).any(|(start, word)| {
        let rest = s[start + word.len()..].trim_start();
        word == "use"
            && rest.strip_prefix("Mix.Project").is_some_and(|after| {
                !after.starts_with(|c: char| c == '.' || c == '_' || c.is_ascii_alphanumeric())
            })
    })
}

/// The keyword list a zero-arity `project` function returns, in source
/// order, or `None` when `code` has no such function with a literal list.
fn project_keywords(code: &str) -> Option<Vec<Keyword<'_>>> {
    let list = def_list(code, "project")?;
    Some(
        split_top_level(list)
            .into_iter()
            .filter_map(|entry| {
                let entry = entry.trim();
                keyword_entry(entry).or_else(|| keyword_tuple(entry))
            })
            .collect(),
    )
}

/// Where an umbrella keeps its child apps.
struct Umbrella {
    apps_dir: PathBuf,
    /// The literal `apps:` selection, when the project declares one.
    apps: Option<Vec<String>>,
}

/// The umbrella layout of the project at `root`, or `None` for a single app.
///
/// Mix's `umbrella?/1` tests `config[:apps_path] != nil`, so a declared
/// `apps_path` decides. Only when `mix.exs` has no literal project keyword
/// list does an `apps/` directory stand in for it.
fn umbrella(root: &Path, keywords: Option<&[Keyword<'_>]>) -> Option<Umbrella> {
    let Some(keywords) = keywords else {
        let apps_dir = root.join("apps");
        return apps_dir.is_dir().then_some(Umbrella {
            apps_dir,
            apps: None,
        });
    };
    let apps_path = keyword(keywords, "apps_path").filter(|value| *value != "nil")?;
    Some(Umbrella {
        apps_dir: root.join(string_literal(apps_path).unwrap_or_else(|| "apps".to_string())),
        apps: keyword(keywords, "apps").and_then(atom_list),
    })
}

/// Resolve the project name from the `app:` keyword or the directory name.
///
/// Returns `Err(MixAppNameUnknown)` only when there is no `app:` atom
/// literal and `root` has no usable final component (none at all, or one
/// that is not UTF-8).
fn project_name(root: &Path, keywords: Option<&[Keyword<'_>]>) -> Result<String, ProjectError> {
    keywords
        .and_then(|k| keyword(k, "app"))
        .and_then(atom_literal)
        .or_else(|| dir_name_str(root))
        .ok_or_else(|| ProjectError::MixAppNameUnknown {
            root: root.to_path_buf(),
        })
}

/// Return the last component of `path` as a `String`, or `None` if it has
/// none or it is not valid UTF-8.
fn dir_name_str(path: &Path) -> Option<String> {
    path.file_name()?.to_str().map(str::to_string)
}

fn load_single_app(
    root: &Path,
    code: &str,
    keywords: Option<&[Keyword<'_>]>,
) -> Result<Project, ProjectError> {
    let name = project_name(root, keywords)?;
    let source_roots = source_roots_of(root, &name, keywords);

    Ok(Project {
        name: name.clone(),
        root: root.to_path_buf(),
        build_tool: BuildTool::Mix,
        apps: vec![App {
            name: name.clone(),
            root: root.to_path_buf(),
        }],
        deps: declared_deps(code, keywords),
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

fn load_umbrella(
    root: &Path,
    code: &str,
    keywords: Option<&[Keyword<'_>]>,
    umbrella: &Umbrella,
) -> Result<Project, ProjectError> {
    let umbrella_name = project_name(root, keywords)?;
    // Umbrella deps are the shared deps declared in the umbrella root
    // mix.exs. Per-app deps live in each child's mix.exs and are an
    // engineering-bounded deferral (see scope doc): Mix merges them per app,
    // and modelling that merge statically is the same shape as the rebar3
    // per-app deferral.
    let umbrella_deps = declared_deps(code, keywords);

    // Mix lists the apps directory unless `apps:` names the children, and
    // a missing directory (a fresh checkout) yields no children.
    let dir_names = match &umbrella.apps {
        Some(apps) => apps.clone(),
        None if umbrella.apps_dir.is_dir() => {
            let mut names = Vec::new();
            for entry in std::fs::read_dir(&umbrella.apps_dir)
                .map_err(|e| io_err(umbrella.apps_dir.clone(), e))?
            {
                let entry = entry.map_err(|e| io_err(umbrella.apps_dir.clone(), e))?;
                // Non-UTF-8 directory names cannot be Mix app atoms.
                if let Some(name) = entry.file_name().to_str() {
                    names.push(name.to_string());
                }
            }
            names.sort();
            names
        }
        None => Vec::new(),
    };

    let mut apps = Vec::new();
    let mut source_roots = Vec::new();
    let mut beam_dirs = Vec::new();

    for child_name in dir_names {
        let app_root = umbrella.apps_dir.join(&child_name);
        // Mix skips a child directory without a regular `mix.exs`
        // (`Mix.Project.apps_paths/1`).
        let app_mix_exs = app_root.join("mix.exs");
        if !app_mix_exs.is_file() {
            continue;
        }

        // The directory names the child app and its build directory
        // (`Mix.Project.apps_paths/1`, `Mix.Dep.Umbrella.unloaded/0`), and
        // Mix refuses to load a child whose `app:` differs from it
        // (`Mix.Dep.Loader`). The child's own project keywords supply its
        // source paths; a child mix.exs that cannot be read uses the
        // defaults.
        let child_code = std::fs::read_to_string(&app_mix_exs)
            .map(|content| strip_comments(&content))
            .unwrap_or_default();
        let child_keywords = project_keywords(project_module(&child_code));
        let child_app = child_keywords
            .as_deref()
            .and_then(|k| keyword(k, "app"))
            .and_then(atom_literal);
        if let Some(app) = child_app.filter(|app| *app != child_name) {
            return Err(ProjectError::MixUmbrellaAppMismatch { dir: app_root, app });
        }
        source_roots.extend(source_roots_of(
            &app_root,
            &child_name,
            child_keywords.as_deref(),
        ));

        apps.push(App {
            name: child_name.clone(),
            root: app_root,
        });
        beam_dirs.push(BeamDir {
            path: root
                .join("_build")
                .join("dev")
                .join("lib")
                .join(&child_name)
                .join("ebin"),
            app: child_name,
        });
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

/// The source directories of the app at `root`: each entry of a literal
/// `elixirc_paths:` and `erlc_paths:` list, relative to `root`.
///
/// Without a literal list (no such keyword, or a value such as
/// `elixirc_paths(Mix.env())` the scan cannot evaluate), Mix's defaults
/// stand in: `lib`, and `src` when that directory exists.
fn source_roots_of(root: &Path, app: &str, keywords: Option<&[Keyword<'_>]>) -> Vec<SourceRoot> {
    let configured = |key| keywords.and_then(|k| keyword(k, key)).and_then(string_list);
    let elixirc = configured("elixirc_paths").unwrap_or_else(|| vec!["lib".to_string()]);
    let erlc = configured("erlc_paths").unwrap_or_else(|| {
        let src = root.join("src").is_dir();
        src.then(|| "src".to_string()).into_iter().collect()
    });
    elixirc
        .into_iter()
        .chain(erlc)
        .map(|path| SourceRoot {
            path: root.join(path),
            app: Some(app.to_string()),
        })
        .collect()
}

// -- dependency extraction ----------------------------------------------------

/// The dependencies the project declares.
///
/// The `deps:` project keyword is either a literal list or a call to a
/// zero-arity function whose body is a literal list (`deps: deps()`). A
/// `mix.exs` without a literal project keyword list falls back to the
/// conventional zero-arity `deps` function.
///
/// Returns an empty vec when the list cannot be read statically. Individual
/// entries that cannot be interpreted are skipped, not fatal: detection
/// never errors on odd `mix.exs` content.
fn declared_deps(code: &str, keywords: Option<&[Keyword<'_>]>) -> Vec<Dep> {
    let list = match keywords {
        Some(keywords) => keyword(keywords, "deps").and_then(|value| {
            if value.starts_with('[') {
                return list_literal(value);
            }
            let name = value.strip_suffix("()").unwrap_or(value);
            let is_name = !name.is_empty() && name.bytes().all(is_ident_byte);
            if is_name { def_list(code, name) } else { None }
        }),
        None => def_list(code, "deps"),
    };
    list.map(|list| {
        split_top_level(list)
            .into_iter()
            .filter_map(dep_from_entry)
            .collect()
    })
    .unwrap_or_default()
}

/// The inner text of the literal list a zero-arity function `name`
/// returns: `def name do [...] end`, `def name, do: [...]`, or the same with
/// `defp` or `name()`. `None` when there is no such definition or its body
/// does not start with a list literal.
fn def_list<'a>(code: &'a str, name: &str) -> Option<&'a str> {
    let mut previous = "";
    for (start, word) in WordScan::new(code) {
        let is_def = matches!(previous, "def" | "defp") && word == name;
        previous = word;
        if !is_def {
            continue;
        }
        let rest = &code[start + name.len()..];
        let rest = rest.strip_prefix("()").unwrap_or(rest).trim_start();
        if let Some(block) = rest
            .strip_prefix("do")
            .filter(|r| r.starts_with(|c: char| c.is_ascii_whitespace()))
        {
            return list_literal(&block[..matching_end(block)?]);
        }
        if let Some(inline) = rest
            .strip_prefix(',')
            .and_then(|r| r.trim_start().strip_prefix("do:"))
        {
            let trimmed = inline.trim_start();
            let inner = leading_list(trimmed)?;
            let after = &trimmed[inner.len() + 2..];
            let rest_of_line = after.split(['\n', '\r', ';']).next().unwrap_or("");
            let rest_trimmed = rest_of_line.trim();
            return (rest_trimmed.is_empty() || rest_trimmed.starts_with('#')).then_some(inner);
        }
        // Another arity or clause; keep looking.
    }
    None
}

/// Given text starting just after a block-opening `do`, return the byte length
/// up to the matching `end`, tracking nested `do`/`fn ... end` blocks.
///
/// A `do:` keyword and an atom such as `:end` open or close nothing.
fn matching_end(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth: usize = 0;
    for (start, word) in WordScan::new(s) {
        let is_atom = start > 0 && bytes[start - 1] == b':';
        let is_keyword = bytes.get(start + word.len()) == Some(&b':');
        if is_atom || is_keyword {
            continue;
        }
        match word {
            "do" | "fn" => depth += 1,
            "end" if depth == 0 => return Some(start),
            "end" => depth -= 1,
            _ => {}
        }
    }
    None
}

/// The inner text of the list literal `s` starts with (after whitespace).
fn leading_list(s: &str) -> Option<&str> {
    let s = s.trim_start();
    s.strip_prefix('[')?;
    let end = matching_bracket(s.as_bytes(), 1)?;
    Some(&s[1..end])
}

/// The inner text of `s` when all of `s` is one list literal.
fn list_literal(s: &str) -> Option<&str> {
    let s = s.trim();
    let inner = leading_list(s)?;
    (inner.len() + 2 == s.len()).then_some(inner)
}

/// Find the index of the `]` matching the `[` whose inner content starts at
/// `start`, honouring nested brackets, braces, parentheses, and literals.
fn matching_bracket(bytes: &[u8], start: usize) -> Option<usize> {
    let mut depth: usize = 0;
    let mut i = start;
    while i < bytes.len() {
        if let Some(end) = literal_end(bytes, i) {
            i = end;
            continue;
        }
        match bytes[i] {
            b'[' | b'{' | b'(' => depth += 1,
            b']' if depth == 0 => return Some(i),
            b']' | b'}' | b')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    None
}

/// Interpret one entry of the Mix deps list as a [`Dep`].
///
/// Mix picks the first SCM that accepts the options: Git (`github:` or
/// `git:`), then Path (`path:` or `in_umbrella: true`), then Hex for
/// anything else. A source option whose value is not a literal, or a Git
/// dependency whose `branch:` / `ref:` / `tag:` selector Mix would reject,
/// yields [`DepSource::Unknown`] carrying the source option key.
fn dep_from_entry(entry: &str) -> Option<Dep> {
    let entry = entry.trim();
    // Bare atom: `:ranch`.
    if let Some(name) = atom_literal(entry) {
        return Some(Dep {
            name,
            requirement: None,
            source: DepSource::Registry,
            root: None,
        });
    }

    // Tuple: `{:name, ...}`.
    let inner = entry.strip_prefix('{')?.strip_suffix('}')?;
    let parts = split_top_level(inner);
    let (first, rest) = parts.split_first()?;
    let name = atom_literal(first.trim())?;

    let mut requirement = None;
    let mut options: Vec<Keyword<'_>> = Vec::new();
    for part in rest {
        let part = part.trim();
        if let Some(option) = keyword_entry(part) {
            options.push(option);
        } else if part.starts_with('"') {
            // The version requirement.
            requirement = string_literal(part);
        } else if let Some(list) = list_literal(part) {
            // `{:dep, "~> 1.0", [only: :dev]}` spells the options list out,
            // where an entry may also be the tuple `{:only, :dev}`.
            options.extend(split_top_level(list).into_iter().filter_map(|option| {
                let option = option.trim();
                keyword_entry(option).or_else(|| keyword_tuple(option))
            }));
        }
    }

    // Mix reads an SCM option only when it is set: `nil` and `false` fall
    // through to the next SCM, as `opts[:github]` does in `Mix.SCM.Git`.
    let option = |key| keyword(&options, key).filter(|v| !matches!(*v, "nil" | "false"));
    let git = [("github", option("github")), ("git", option("git"))]
        .into_iter()
        .find_map(|(key, value)| Some((key, value?)));

    let source = if let Some((key, value)) = git {
        // Mix accepts at most one of `branch:`, `ref:` and `tag:`, given
        // once, and its value must be a string.
        let mut selectors = options
            .iter()
            .filter(|(k, _)| matches!(*k, "branch" | "ref" | "tag"))
            .map(|(_, v)| string_literal(v));
        let reference = match (selectors.next(), selectors.next()) {
            (None, _) => Ok(None),
            (Some(Some(reference)), None) => Ok(Some(reference)),
            _ => Err(()),
        };
        match (string_literal(value), reference) {
            (Some(url), Ok(reference)) => DepSource::Git { url, reference },
            _ => DepSource::Unknown(key.to_string()),
        }
    } else if let Some(value) = option("path") {
        match string_literal(value) {
            Some(path) => DepSource::Path(PathBuf::from(path)),
            None => DepSource::Unknown("path".to_string()),
        }
    } else if let Some(value) = option("in_umbrella") {
        // `Mix.SCM.Path` resolves an in-umbrella dep to its sibling directory.
        match value {
            "true" => DepSource::Path(PathBuf::from(format!("../{name}"))),
            _ => DepSource::Unknown("in_umbrella".to_string()),
        }
    } else {
        DepSource::Registry
    };

    Some(Dep {
        name,
        requirement,
        source,
        root: None,
    })
}

// -- literals -----------------------------------------------------------------

/// Parse a `key: value` keyword pair, returning `(key, value)` with the
/// value trimmed. Only matches the Elixir keyword form: an identifier key
/// (optionally ending in `?` or `!`) directly followed by `:` and then
/// whitespace, which may be a line break.
fn split_keyword(part: &str) -> Option<Keyword<'_>> {
    let (key, value) = part.split_once(':')?;
    let ident = key.strip_suffix(['?', '!']).unwrap_or(key);
    let key_ok = !ident.is_empty() && ident.bytes().all(is_ident_byte);
    let spaced = value.starts_with(|c: char| c.is_whitespace());
    (key_ok && spaced).then(|| (key, value.trim()))
}

/// A keyword entry in either label spelling: `key: value` or
/// `"key": value`. A quoted label with an escape is not read.
fn keyword_entry(part: &str) -> Option<Keyword<'_>> {
    if let Some(entry) = split_keyword(part) {
        return Some(entry);
    }
    let end = quoted_end(part.as_bytes(), 1, b'"').filter(|_| part.starts_with('"'))?;
    let key = &part[1..end - 1];
    let value = part[end..].strip_prefix(':')?;
    let spaced = value.starts_with(|c: char| c.is_whitespace());
    (spaced && !key.contains('\\')).then(|| (key, value.trim()))
}

/// A keyword list entry written as its tuple: `{:key, value}` or
/// `{:"key", value}`.
fn keyword_tuple(part: &str) -> Option<Keyword<'_>> {
    let inner = part.strip_prefix('{')?.strip_suffix('}')?;
    let [key, value] = split_top_level(inner)[..] else {
        return None;
    };
    let key = key.trim().strip_prefix(':')?;
    let key = match key.strip_prefix('"') {
        Some(quoted) => quoted
            .strip_suffix('"')
            .filter(|k| !k.contains(['"', '\\']))?,
        None => key,
    };
    let ident = key.strip_suffix(['?', '!']).unwrap_or(key);
    let ok = !ident.is_empty() && ident.bytes().all(is_ident_byte);
    ok.then(|| (key, value.trim()))
}

/// The atom named by `s` when all of `s` is an atom literal: `:name` (with
/// an optional trailing `?` or `!`) or `:"quoted name"`.
fn atom_literal(s: &str) -> Option<String> {
    let rest = s.strip_prefix(':')?;
    if rest.starts_with('"') {
        return string_literal(rest).filter(|name| !name.is_empty());
    }
    let ident = rest.strip_suffix(['?', '!']).unwrap_or(rest);
    let ok = !ident.is_empty() && ident.bytes().all(|b| is_ident_byte(b) || b == b'@');
    ok.then(|| rest.to_string())
}

/// The atoms of `s` when all of `s` is a list of atom literals.
fn atom_list(s: &str) -> Option<Vec<String>> {
    split_top_level(list_literal(s)?)
        .into_iter()
        .map(|entry| atom_literal(entry.trim()))
        .collect()
}

/// The strings of `s` when all of `s` is a list of string literals.
fn string_list(s: &str) -> Option<Vec<String>> {
    split_top_level(list_literal(s)?)
        .into_iter()
        .map(string_literal)
        .collect()
}

/// The text of `s` when all of `s` is one double-quoted string literal.
///
/// `\"` and `\\` are decoded. Any other escape, an interpolation, or a
/// heredoc is not statically readable here and returns `None`.
fn string_literal(s: &str) -> Option<String> {
    let s = s.trim();
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'"') || s.starts_with("\"\"\"") {
        return None;
    }
    if quoted_end(bytes, 1, b'"')? != bytes.len() {
        return None;
    }
    let body = &s[1..s.len() - 1];
    if body.contains("#{") {
        return None;
    }
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next()? {
                escaped @ ('"' | '\\') => out.push(escaped),
                _ => return None,
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

/// Split `s` on top-level commas, ignoring commas nested inside brackets,
/// braces, or parentheses and inside literals. Blank pieces are dropped.
fn split_top_level(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut parts = Vec::new();
    let mut depth: usize = 0;
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if let Some(end) = literal_end(bytes, i) {
            i = end;
            continue;
        }
        match bytes[i] {
            b'[' | b'{' | b'(' => depth += 1,
            b']' | b'}' | b')' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(&s[start..]);
    parts.retain(|part| !part.trim().is_empty());
    parts
}

// -- lexical scan -------------------------------------------------------------
//
// The scan understands only what it needs to find keyword lists and
// `do ... end` blocks: comments, string and charlist literals (including
// heredocs), and character literals. Sigils are not recognised.

/// Return `content` with every comment removed. A `#` outside a literal
/// starts a comment that runs to the end of its line.
fn strip_comments(content: &str) -> String {
    let bytes = content.as_bytes();
    let mut out = String::with_capacity(content.len());
    let mut kept = 0;
    let mut i = 0;
    while i < bytes.len() {
        if let Some(end) = literal_end(bytes, i) {
            i = end;
            continue;
        }
        if bytes[i] == b'#' {
            out.push_str(&content[kept..i]);
            i = bytes[i..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |offset| i + offset);
            kept = i;
            continue;
        }
        i += 1;
    }
    out.push_str(&content[kept..]);
    out
}

/// When `bytes[i]` opens a literal, the index just past its end (the input
/// length when it is unterminated). Recognises double-quoted strings and
/// single-quoted charlists, their triple-quoted heredoc forms, and
/// character literals such as `?#` outside identifiers like `valid?`.
fn literal_end(bytes: &[u8], i: usize) -> Option<usize> {
    match bytes[i] {
        quote @ (b'"' | b'\'') => {
            let triple = [quote; 3];
            if bytes[i..].starts_with(&triple) {
                let body = i + 3;
                let close = bytes[body..].windows(3).position(|w| w == triple);
                return Some(close.map_or(bytes.len(), |offset| body + offset + 3));
            }
            Some(quoted_end(bytes, i + 1, quote).unwrap_or(bytes.len()))
        }
        b'?' if i == 0 || !is_ident_byte(bytes[i - 1]) => {
            let width = if bytes.get(i + 1) == Some(&b'\\') {
                3
            } else {
                2
            };
            Some((i + width).min(bytes.len()))
        }
        _ => None,
    }
}

/// The index just past the closing `quote` of a literal whose content
/// starts at `i`, honouring backslash escapes, or `None` when unterminated.
fn quoted_end(bytes: &[u8], mut i: usize, quote: u8) -> Option<usize> {
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b if b == quote => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Iterator over identifier words in a string with their start offsets, used
/// for keyword-balanced `do`/`end` scanning. Words are maximal runs of
/// `[A-Za-z0-9_]`; literals are stepped over so an `end` inside a string is
/// not counted.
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
            if let Some(end) = literal_end(self.bytes, self.i) {
                self.i = end;
                continue;
            }
            if is_ident_byte(self.bytes[self.i]) {
                let start = self.i;
                while self.i < self.bytes.len() && is_ident_byte(self.bytes[self.i]) {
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

    /// The `app:` atom literal of `src`'s project keyword list.
    fn app_name(src: &str) -> Option<String> {
        let code = strip_comments(src);
        let keywords = project_keywords(project_module(&code))?;
        keyword(&keywords, "app").and_then(atom_literal)
    }

    /// Wrap keyword-list text in a block-form `def project`.
    fn project_src(items: &str) -> String {
        format!(
            "defmodule X.MixProject do\n  def project do\n    [\n      {items}\n    ]\n  end\nend\n"
        )
    }

    fn is_umbrella(root: &Path, src: &str) -> bool {
        let code = strip_comments(src);
        umbrella(root, project_keywords(project_module(&code)).as_deref()).is_some()
    }

    /// Dependencies declared in `src`, as `detect_mix` reads them.
    fn parse_deps(src: &str) -> Vec<Dep> {
        let code = strip_comments(src);
        let module = project_module(&code);
        declared_deps(module, project_keywords(module).as_deref())
    }

    // app name -----------------------------------------------------------------

    #[test]
    fn app_name_basic() {
        let src = project_src("app: :my_app,\n      version: \"0.1.0\",");
        assert_eq!(app_name(&src), Some("my_app".to_string()));
    }

    #[test]
    fn app_name_inline_project() {
        let src = "def project, do: [app: :inline_app, version: \"0.1.0\"]\n";
        assert_eq!(app_name(src), Some("inline_app".to_string()));
    }

    #[test]
    fn app_name_missing() {
        assert_eq!(app_name("defmodule X do\nend\n"), None);
        assert_eq!(app_name(&project_src("version: \"0.1.0\"")), None);
    }

    #[test]
    fn app_name_quoted_hyphenated() {
        // Non-standard but syntactically valid: `:"my-app"` admits
        // characters bare-atom syntax does not (hyphen, dot, etc.).
        let src = project_src("app: :\"my-app\",");
        assert_eq!(app_name(&src), Some("my-app".to_string()));
    }

    #[test]
    fn app_name_quoted_empty_is_absent() {
        assert_eq!(app_name(&project_src("app: :\"\",")), None);
    }

    #[test]
    fn app_name_attribute_is_not_static() {
        assert_eq!(app_name(&project_src("app: @app,")), None);
    }

    #[test]
    fn app_name_ignores_comments() {
        let src = "# app: :deprecated_app\ndefmodule X.MixProject do\n  def project do\n    [app: :real_app, version: \"0.1.0\"] # app: :old_name\n  end\nend\n";
        assert_eq!(app_name(src), Some("real_app".to_string()));
        let commented = project_src("# app: :ghost_app\n      version: \"0.1.0\"");
        assert_eq!(app_name(&commented), None);
    }

    #[test]
    fn app_name_skips_app_key_inside_dep_tuple() {
        let src = project_src("deps: [{:foo, \"~> 1.0\", app: :wrong_dep}],\n      app: :real_app");
        assert_eq!(app_name(&src), Some("real_app".to_string()));
    }

    #[test]
    fn app_name_skips_app_text_inside_a_string() {
        let src = project_src("description: \"app: :fake\",\n      app: :live_app");
        assert_eq!(app_name(&src), Some("live_app".to_string()));
    }

    // umbrella -----------------------------------------------------------------

    #[test]
    fn umbrella_via_apps_path() {
        let dir = tempfile::tempdir().unwrap();
        assert!(is_umbrella(dir.path(), &project_src("apps_path: \"apps\"")));
    }

    #[test]
    fn umbrella_apps_path_commented_out_is_single_app() {
        let dir = tempfile::tempdir().unwrap();
        let src = project_src("# apps_path: \"custom_apps\",\n      app: :my_app");
        assert!(!is_umbrella(dir.path(), &src));
    }

    #[test]
    fn umbrella_via_apps_dir_without_project_keywords() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("apps")).unwrap();
        assert!(is_umbrella(dir.path(), ""));
    }

    #[test]
    fn not_umbrella() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_umbrella(dir.path(), &project_src("app: :my_app")));
    }

    #[test]
    fn umbrella_apps_path_nil_is_single_app() {
        // Mix's umbrella?/1 checks config[:apps_path] != nil.
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_umbrella(dir.path(), &project_src("apps_path: nil")));
    }

    #[test]
    fn umbrella_apps_path_nil_beats_an_existing_apps_dir() {
        // `apps_path: nil` is not absence: a project keyword list with a nil
        // `apps_path` is a single app even where a conventional `apps/`
        // directory exists, because only the no-keywords fallback consults
        // `apps/`.
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("apps")).unwrap();
        assert!(!is_umbrella(dir.path(), &project_src("apps_path: nil")));
    }

    // lexical scan -------------------------------------------------------------

    #[test]
    fn strip_comments_keeps_hashes_inside_literals() {
        let src = "a = \"x # y\" # gone\nb = ?# # gone\nc = '#' \"\"\"\n# kept\n\"\"\"\n";
        assert_eq!(
            strip_comments(src),
            "a = \"x # y\" \nb = ?# \nc = '#' \"\"\"\n# kept\n\"\"\"\n"
        );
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
        // Empty mix.exs: the app name falls back to the directory name.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("mix.exs"), "").unwrap();
        let project = detect_mix(dir.path()).unwrap().unwrap();
        assert_eq!(project.apps.len(), 1);
        let expected = dir.path().file_name().unwrap().to_str().unwrap();
        assert_eq!(project.apps[0].name, expected);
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
        let apps = dir.path().join("apps");
        let build = dir.path().join("_build/dev/lib");
        assert_eq!(
            project.apps,
            ["alpha", "bravo"].map(|name| App {
                name: name.to_string(),
                root: apps.join(name),
            })
        );
        assert_eq!(
            project.source_roots,
            ["alpha", "bravo"].map(|name| SourceRoot {
                path: apps.join(name).join("lib"),
                app: Some(name.to_string()),
            })
        );
        assert_eq!(
            project.beam_dirs,
            ["alpha", "bravo"].map(|name| BeamDir {
                path: build.join(name).join("ebin"),
                app: name.to_string(),
            })
        );
    }

    #[test]
    fn detect_mix_umbrella_child_app_must_match_its_directory() {
        // Mix names an umbrella child, and its build directory, after the
        // directory, and refuses to load a child whose `app:` differs.
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "mix.exs",
            "def project, do: [apps_path: \"apps\"]\n",
        );
        write(dir.path(), "apps/alpha/mix.exs", &child_mix_exs("other"));
        let err = detect_mix(dir.path()).unwrap_err();
        assert!(
            matches!(&err, ProjectError::MixUmbrellaAppMismatch { dir: d, app } if *d == dir.path().join("apps/alpha") && app == "other"),
            "{err:?}"
        );

        // A child whose `app:` the scan cannot read keeps the directory name.
        write(
            dir.path(),
            "apps/alpha/mix.exs",
            "def project, do: [app: @app]\n",
        );
        let project = detect_mix(dir.path()).unwrap().unwrap();
        assert_eq!(app_names(&project), ["alpha"]);
        assert_eq!(
            project.beam_dirs,
            [BeamDir {
                path: dir.path().join("_build/dev/lib/alpha/ebin"),
                app: "alpha".to_string(),
            }]
        );
    }

    #[test]
    fn detect_mix_source_roots_follow_literal_compiler_paths() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "mix.exs",
            "def project do\n  [app: :p, elixirc_paths: [\"lib\", \"test/support\"], erlc_paths: [\"erl\"]]\nend\n",
        );
        let project = detect_mix(dir.path()).unwrap().unwrap();
        let paths: Vec<_> = project
            .source_roots
            .iter()
            .map(|r| r.path.clone())
            .collect();
        assert_eq!(
            paths,
            ["lib", "test/support", "erl"].map(|p| dir.path().join(p))
        );
    }

    #[test]
    fn detect_mix_source_roots_default_when_paths_are_not_literal() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "mix.exs",
            "def project, do: [app: :p, elixirc_paths: elixirc_paths(Mix.env())]\n",
        );
        let project = detect_mix(dir.path()).unwrap().unwrap();
        let paths: Vec<_> = project
            .source_roots
            .iter()
            .map(|r| r.path.clone())
            .collect();
        assert_eq!(paths, [dir.path().join("lib")]);
    }

    #[test]
    fn detect_mix_umbrella_child_source_roots_come_from_the_child() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "mix.exs",
            "def project, do: [apps_path: \"apps\"]\n",
        );
        write(
            dir.path(),
            "apps/alpha/mix.exs",
            "def project, do: [app: :alpha, elixirc_paths: [\"source\"]]\n",
        );
        let project = detect_mix(dir.path()).unwrap().unwrap();
        assert_eq!(
            project.source_roots,
            [SourceRoot {
                path: dir.path().join("apps/alpha/source"),
                app: Some("alpha".to_string()),
            }]
        );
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
        assert_eq!(
            project.source_roots,
            ["lib", "src"].map(|p| SourceRoot {
                path: dir.path().join(p),
                app: Some("my_nif".to_string()),
            })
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
        assert_eq!(
            dep(&deps, "gitdep").source,
            DepSource::Git {
                url: "example/gitdep".to_string(),
                reference: None,
            }
        );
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
        assert_eq!(
            deps,
            [Dep {
                name: "phoenix".to_string(),
                requirement: Some("~> 1.7".to_string()),
                source: DepSource::Registry,
                root: None,
            }]
        );
    }

    #[test]
    fn parse_deps_unset_scm_option_falls_through() {
        // `opts[:github]` is falsy for `nil` and `false`, so Mix moves on to
        // `git:`, then to the Path and Hex SCMs.
        let deps = parse_deps(&deps_src(
            "[{:a, git: \"https://x/a.git\", github: nil},\n     \
             {:b, github: false, path: \"../b\"},\n     \
             {:c, \"~> 1.0\", git: nil, path: nil}]",
        ));
        assert_eq!(
            dep(&deps, "a").source,
            DepSource::Git {
                url: "https://x/a.git".to_string(),
                reference: None,
            }
        );
        assert_eq!(
            dep(&deps, "b").source,
            DepSource::Path(PathBuf::from("../b"))
        );
        assert_eq!(dep(&deps, "c").source, DepSource::Registry);
    }

    #[test]
    fn parse_deps_git_selector_mix_rejects_is_unknown() {
        // Mix accepts one of branch/ref/tag, given once, with a string value.
        let deps = parse_deps(&deps_src(
            "[{:a, git: \"https://x/a.git\", tag: \"v1\", branch: \"main\"},\n     \
             {:b, github: \"o/b\", tag: \"v1\", tag: \"v2\"},\n     \
             {:c, git: \"https://x/c.git\", ref: @sha},\n     \
             {:d, git: \"https://x/d.git\", branch: \"main\", only: :dev}]",
        ));
        assert_eq!(
            dep(&deps, "a").source,
            DepSource::Unknown("git".to_string())
        );
        assert_eq!(
            dep(&deps, "b").source,
            DepSource::Unknown("github".to_string())
        );
        assert_eq!(
            dep(&deps, "c").source,
            DepSource::Unknown("git".to_string())
        );
        // The tuple and quoted-label spellings of a keyword entry count too.
        let spelled = parse_deps(&deps_src(
            "[{:e, [{:branch, \"one\"}, git: \"https://x/e.git\", tag: \"two\"]},\n     \
             {:f, git: \"https://x/f.git\", \"tag\": \"v1\", ref: \"abc\"},\n     \
             {:g, [{:git, \"https://x/g.git\"}, {:\"tag\", \"v2\"}]}]",
        ));
        assert_eq!(
            dep(&spelled, "e").source,
            DepSource::Unknown("git".to_string())
        );
        assert_eq!(
            dep(&spelled, "f").source,
            DepSource::Unknown("git".to_string())
        );
        assert_eq!(
            dep(&spelled, "g").source,
            DepSource::Git {
                url: "https://x/g.git".to_string(),
                reference: Some("v2".to_string()),
            }
        );
        assert_eq!(
            dep(&deps, "d").source,
            DepSource::Git {
                url: "https://x/d.git".to_string(),
                reference: Some("main".to_string()),
            }
        );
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

    #[test]
    fn parse_deps_inline_form_does_not_read_a_later_block() {
        let src = "defmodule X.MixProject do\n  use Mix.Project\n  def project, do: [app: :x, deps: deps()]\n  defp deps, do: [{:jason, \"~> 1.4\"}]\n  defp aliases do\n    [setup: [\"deps.get\"]]\n  end\nend\n";
        let deps = parse_deps(src);
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].name, "jason");
    }

    #[test]
    fn parse_deps_follows_the_project_deps_keyword() {
        let src = "defmodule X.MixProject do\n  def project, do: [app: :x, deps: project_deps()]\n  defp project_deps, do: [{:a, \"~> 1.0\"}]\nend\n";
        let deps = parse_deps(src);
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].name, "a");
    }

    #[test]
    fn parse_deps_reads_an_inline_project_deps_list() {
        let src = "def project, do: [app: :x, deps: [{:a, \"~> 1.0\"}, :b]]\n";
        let names: Vec<String> = parse_deps(src).into_iter().map(|d| d.name).collect();
        assert_eq!(names, ["a", "b"]);
    }

    #[test]
    fn parse_deps_ignores_keywords_in_comments() {
        let src = "defp deps do\n    # deps end up in mix.lock; do not edit by hand\n    [{:jason, \"~> 1.4\"}]\n  end\n";
        let deps = parse_deps(src);
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].name, "jason");
    }

    #[test]
    fn parse_deps_keeps_entries_after_comment_lines() {
        // The `mix new` template comments, with real deps added after them.
        let list = "[\n      # {:dep_from_hexpm, \"~> 0.3.0\"},\n      \
                    # {:dep_from_git, git: \"https://github.com/elixir-lang/my_dep.git\", tag: \"0.1.0\"}\n      \
                    {:jason, \"~> 1.4\"}, # json\n      \
                    {:plug, \"~> 1.16\"}\n    ]";
        let names: Vec<String> = parse_deps(&deps_src(list))
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert_eq!(names, ["jason", "plug"]);
    }

    #[test]
    fn parse_deps_reads_a_bracketed_options_list() {
        let deps = parse_deps(&deps_src(
            "[{:c, \"~> 1.0\", [only: :dev, path: \"../c\"]}]",
        ));
        assert_eq!(deps[0].source, DepSource::Path(PathBuf::from("../c")));
        assert_eq!(deps[0].requirement.as_deref(), Some("~> 1.0"));
    }

    #[test]
    fn parse_deps_keeps_the_requirement_of_scm_deps() {
        // Mix checks the requirement against a git or path dep's version.
        let deps = parse_deps(&deps_src(
            "[{:g, \"~> 2.0\", git: \"https://x/g.git\"}, {:p, \"~> 1.0\", path: \"../p\"}]",
        ));
        assert_eq!(dep(&deps, "g").requirement.as_deref(), Some("~> 2.0"));
        assert_eq!(dep(&deps, "p").requirement.as_deref(), Some("~> 1.0"));
    }

    #[test]
    fn parse_deps_in_umbrella_is_a_sibling_path() {
        let deps = parse_deps(&deps_src("[{:sibling, in_umbrella: true}]"));
        assert_eq!(deps[0].source, DepSource::Path(PathBuf::from("../sibling")));
    }

    #[test]
    fn parse_deps_hg_option_is_not_a_mix_scm() {
        // Mix has no hg SCM; such a dep falls through to Hex.
        let deps = parse_deps(&deps_src("[{:h, \"~> 1.0\", hg: \"https://x/h\"}]"));
        assert_eq!(deps[0].source, DepSource::Registry);
    }

    #[test]
    fn parse_deps_decodes_escaped_quotes() {
        let deps = parse_deps(&deps_src("[{:p, path: \"odd\\\"dir\"}]"));
        assert_eq!(deps[0].source, DepSource::Path(PathBuf::from("odd\"dir")));
    }

    // project keywords -------------------------------------------------------

    fn write(dir: &Path, rel: &str, content: &str) {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn child_mix_exs(app: &str) -> String {
        format!(
            "defmodule C.MixProject do\n  def project, do: [app: :{app}, version: \"0.1.0\"]\nend\n"
        )
    }

    fn app_names(project: &Project) -> Vec<&str> {
        project.apps.iter().map(|a| a.name.as_str()).collect()
    }

    #[test]
    fn detect_mix_umbrella_uses_the_configured_apps_path() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "mix.exs",
            "defmodule U.MixProject do\n  def project, do: [apps_path: \"components\"]\nend\n",
        );
        write(
            dir.path(),
            "components/alpha/mix.exs",
            &child_mix_exs("alpha"),
        );
        let project = detect_mix(dir.path()).unwrap().unwrap();
        assert_eq!(app_names(&project), ["alpha"]);
        assert_eq!(project.apps[0].root, dir.path().join("components/alpha"));
    }

    #[test]
    fn detect_mix_apps_path_text_in_a_string_is_not_an_umbrella() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "mix.exs",
            "defmodule X.MixProject do\n  def project do\n    [app: :x, description: \"no apps_path: \\\"apps\\\" here\"]\n  end\nend\n",
        );
        let project = detect_mix(dir.path()).unwrap().unwrap();
        assert_eq!(app_names(&project), ["x"]);
    }

    #[test]
    fn detect_mix_reads_the_project_app_not_a_dep_option() {
        // The formatter splits a long dep tuple, leaving `app:` on its own line.
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "mix.exs",
            "defmodule X.MixProject do\n  defp deps do\n    [\n      {:dep, \"~> 1.0\",\n       app: :other}\n    ]\n  end\n  def project, do: [app: :real, deps: deps()]\nend\n",
        );
        let project = detect_mix(dir.path()).unwrap().unwrap();
        assert_eq!(project.name, "real");
    }

    #[test]
    fn detect_mix_quoted_app_name_may_contain_a_hash() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "mix.exs",
            "def project, do: [app: :\"my#app\"]\n",
        );
        let project = detect_mix(dir.path()).unwrap().unwrap();
        assert_eq!(project.name, "my#app");
    }

    #[test]
    fn detect_mix_umbrella_skips_child_dirs_without_mix_exs() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "mix.exs",
            "def project, do: [apps_path: \"apps\"]\n",
        );
        write(dir.path(), "apps/alpha/mix.exs", &child_mix_exs("alpha"));
        write(dir.path(), "apps/notes/README.md", "not an app\n");
        let project = detect_mix(dir.path()).unwrap().unwrap();
        assert_eq!(app_names(&project), ["alpha"]);
    }

    #[test]
    fn detect_mix_umbrella_honours_an_apps_list() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "mix.exs",
            "def project, do: [apps_path: \"apps\", apps: [:bravo]]\n",
        );
        write(dir.path(), "apps/alpha/mix.exs", &child_mix_exs("alpha"));
        write(dir.path(), "apps/bravo/mix.exs", &child_mix_exs("bravo"));
        let project = detect_mix(dir.path()).unwrap().unwrap();
        assert_eq!(app_names(&project), ["bravo"]);
    }

    #[test]
    fn detect_mix_apps_dir_without_apps_path_is_a_single_app() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "mix.exs", "def project, do: [app: :solo]\n");
        write(dir.path(), "apps/alpha/mix.exs", &child_mix_exs("alpha"));
        let project = detect_mix(dir.path()).unwrap().unwrap();
        assert_eq!(app_names(&project), ["solo"]);
    }

    #[test]
    fn detect_mix_reads_the_module_that_uses_mix_project() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "mix.exs",
            "defmodule Helper do\n  def project, do: [app: :wrong, apps_path: \"apps\"]\n  defp deps, do: [{:wrong_dep, \"~> 1.0\"}]\nend\n\n\
             defmodule Right.MixProject do\n  use Mix.Project\n  def project, do: [app: :right, deps: deps()]\n  defp deps, do: [{:right_dep, \"~> 1.0\"}]\nend\n",
        );
        let project = detect_mix(dir.path()).unwrap().unwrap();
        assert_eq!(app_names(&project), ["right"]);
        let deps: Vec<&str> = project.deps.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(deps, ["right_dep"]);
    }

    #[test]
    fn detect_mix_keyword_values_may_start_on_the_next_line() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "mix.exs",
            "def project do\n  [\n    apps_path:\n      \"components\",\n    apps:\n      [:alpha]\n  ]\nend\n",
        );
        write(
            dir.path(),
            "components/alpha/mix.exs",
            &child_mix_exs("alpha"),
        );
        write(
            dir.path(),
            "components/bravo/mix.exs",
            &child_mix_exs("bravo"),
        );
        let project = detect_mix(dir.path()).unwrap().unwrap();
        assert_eq!(app_names(&project), ["alpha"]);

        let deps = parse_deps(&deps_src("[{:x, [path:\n   \"../x\"]}]"));
        assert_eq!(deps[0].source, DepSource::Path(PathBuf::from("../x")));
    }

    #[test]
    fn parse_deps_in_umbrella_needs_a_literal_true() {
        let deps = parse_deps(&deps_src(
            "[{:a, in_umbrella: @enabled}, {:b, \"~> 1.0\", in_umbrella: false}]",
        ));
        assert_eq!(
            dep(&deps, "a").source,
            DepSource::Unknown("in_umbrella".to_string())
        );
        assert_eq!(dep(&deps, "b").source, DepSource::Registry);
    }

    #[test]
    fn detect_mix_skips_inline_defmodule_supports_quoted_and_tuple_keywords_and_rejects_concat_list()
     {
        // Inline `defmodule Helper, do: ...` before the real MixProject must not steal the block.
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "mix.exs",
            "defmodule Helper, do: def helper, do: :ok\n\
             defmodule Real.MixProject do\n\
               use Mix.Project\n\
               def project do\n\
                 [\"app\": :real_app, {:version, \"0.1.0\"}, deps: [{:plug, \"~> 1.0\"}]]\n\
               end\n\
             end\n",
        );
        let project = detect_mix(dir.path()).unwrap().unwrap();
        assert_eq!(project.name, "real_app");
        assert_eq!(project.deps.len(), 1);
        assert_eq!(project.deps[0].name, "plug");

        // `def deps do [...] ++ extra() end` is NOT a plain list literal and must return no deps.
        let dir2 = tempfile::tempdir().unwrap();
        write(
            dir2.path(),
            "mix.exs",
            "defmodule Concat.MixProject do\n\
               use Mix.Project\n\
               def project do\n\
                 [app: :concat_app] ++ extra()\n\
               end\n\
               defp deps do\n\
                 [{:a, \"~> 1.0\"}] ++ more()\n\
               end\n\
             end\n",
        );
        let project2 = detect_mix(dir2.path()).unwrap().unwrap();
        assert!(
            project2.deps.is_empty(),
            "concat list must not be parsed as plain list: {:?}",
            project2.deps
        );
    }
}
