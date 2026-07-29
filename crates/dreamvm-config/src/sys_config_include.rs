//! I/O-aware `sys.config` loader with `{config, Path}` include chaining.
//!
//! ## What this module does
//!
//! OTP's boot system recognises a `{config, Path}` tuple on the command line
//! as "load another .config file and inline its contents." DREAM extends that
//! contract to within-file entries: a `sys.config` may contain entries of the
//! form `{config, "other.config"}` (a 2-tuple whose first element is the atom
//! `config` and whose second element is an Erlang charlist path). These entries
//! are recursively expanded, with relative paths resolved against the parent
//! file's directory.
//!
//! ## Why not extend `erly-config`?
//!
//! `erly-config` is a sans-io crate: bytes in, typed value out. It
//! deliberately does not perform file I/O. Include chaining requires I/O at
//! the point of expansion, so it lives here instead.
//!
//! `erly-config`'s `parse_sys_config` currently rejects `{config, "path"}`
//! entries with `SysConfigError::EnvNotProplist` (the second element is a
//! charlist, not a proplist). This module pre-processes raw Erlang terms
//! directly before delegating to `parse_sys_config` for individual app
//! entries.
//!
//! ## Cycle detection and depth limit
//!
//! A `HashSet<PathBuf>` of absolute, canonicalised paths is threaded through
//! the recursion. Revisiting a path returns `SysConfigIncludeError::CycleDetected`.
//!
//! Additionally, a hard depth cap of [`MAX_INCLUDE_DEPTH`] (8) is applied.
//! This guards against non-cyclical but arbitrarily deep include chains that
//! could exhaust the call stack. Exceeding the cap returns
//! `SysConfigIncludeError::DepthLimitExceeded`.
//!
//! ## OTP semantics
//!
//! Source order is preserved: an included file's entries are spliced into the
//! output at the include's position, maintaining positional last-wins semantics
//! for `SysConfig::merged_env`. This mirrors `check_conf_sys/4` in
//! `application_controller.erl`. Include names are normalised to end in
//! `.config`, whether or not the source entry supplies the suffix.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use erly_config::{SysConfig, SysConfigEntry, SysConfigError, parse_sys_config};
use erly_erl_term::Term;

/// Hard cap on `{config, Path}` include nesting depth.
///
/// Prevents non-cyclical but arbitrarily deep chains from exhausting the call
/// stack. OTP does not document a cap; 8 levels is a generous upper bound for
/// any real deployment split across release / base / per-env / per-node layers.
const MAX_INCLUDE_DEPTH: u32 = 8;

/// Error from [`load_sys_config`].
#[derive(Debug, thiserror::Error)]
pub enum SysConfigIncludeError {
    /// A `{config, Path}` or string include referred to a file that could not
    /// be read (missing, permission denied, etc.).
    #[error("include not found: {path}: {source}")]
    IncludeNotFound {
        /// The path that could not be read.
        path: PathBuf,
        /// The underlying I/O error.
        source: std::io::Error,
    },
    /// A cycle was detected: `path` was already in the current include stack.
    #[error("cycle detected: {path} is already in the include chain")]
    CycleDetected {
        /// The path that was revisited.
        path: PathBuf,
    },
    /// The file did not parse as a valid Erlang term.
    #[error("parse error in {path}: {source}")]
    ParseError {
        /// The file that failed to parse.
        path: PathBuf,
        /// The underlying parse error.
        source: erly_erl_term::ParseError,
    },
    /// The top-level term was not a list.
    #[error("sys.config in {path}: top-level term is not a list")]
    NotAList {
        /// The file with the bad structure.
        path: PathBuf,
    },
    /// The file contained more than one term (OTP requires exactly one).
    #[error("sys.config in {path}: file contains {count} terms; exactly 1 is required")]
    TrailingTerm {
        /// The file with trailing terms.
        path: PathBuf,
        /// Number of terms found.
        count: usize,
    },
    /// An entry that was neither `{App, Env}`, `{config, Path}`, nor a string
    /// include parsed as an invalid app entry.
    #[error("sys.config in {path}: {source}")]
    InvalidEntry {
        /// The file containing the invalid entry.
        path: PathBuf,
        /// The structural validation error from `erly-config`. Boxed to keep
        /// the enum variant size down (clippy::result_large_err).
        source: Box<SysConfigError>,
    },
    /// An OTP-style string include loaded a child that itself contains a
    /// string include.
    #[error("sys.config in {path}: nested string include is invalid: {nested_path}")]
    NestedStringInclude {
        /// The child file containing the nested include.
        path: PathBuf,
        /// The nested include path as written in the child file.
        nested_path: String,
    },
    /// The root path could not be canonicalised.
    #[error("cannot canonicalise {path}: {source}")]
    CanonicaliseFailed {
        /// The path that failed to canonicalise.
        path: PathBuf,
        /// The underlying I/O error.
        source: std::io::Error,
    },
    /// The include chain exceeded the configured maximum depth.
    ///
    /// Returned before recursing into the next level so the stack is always
    /// bounded. This is a hard cap, not a cycle: the path itself may not have
    /// been visited before.
    #[error("include depth limit ({limit}) exceeded at {path}")]
    DepthLimitExceeded {
        /// The path that would have been the next level.
        path: PathBuf,
        /// The limit that was hit.
        limit: u32,
    },
}

/// Load a `sys.config` file from disk, recursively expanding any
/// `{config, "other.config"}` (and OTP-style string) include entries.
///
/// ## Include forms recognised
///
/// - `{config, "path"}`, a DREAM extension: a 2-tuple whose first
///   element is the atom `config` and whose second element is an Erlang
///   charlist string. This form is expanded recursively (the included file
///   may itself contain further includes up to any depth, subject to cycle
///   detection).
/// - `"path"` (bare Erlang charlist), the standard OTP string-include
///   form; expanded one level per OTP semantics (nested string includes in
///   the child are rejected with `InvalidEntry`).
///
/// ## Path resolution
///
/// Include names gain a `.config` suffix when omitted, matching
/// `application_controller:check_conf_sys/4`.
///
/// Relative paths are resolved against the **parent file's directory**,
/// matching OTP's `filename:dirname` + join behaviour from `check_conf_sys/4`.
///
/// ## Cycle detection
///
/// Paths are canonicalised before being added to the `seen` set. A revisit
/// returns [`SysConfigIncludeError::CycleDetected`].
///
/// # Errors
///
/// Returns a [`SysConfigIncludeError`] variant for any failure: a missing or
/// unreadable include ([`SysConfigIncludeError::IncludeNotFound`]), a cycle
/// ([`SysConfigIncludeError::CycleDetected`]), a parse error
/// ([`SysConfigIncludeError::ParseError`]), a structural mismatch
/// ([`SysConfigIncludeError::NotAList`] / [`SysConfigIncludeError::TrailingTerm`]
/// / [`SysConfigIncludeError::InvalidEntry`] /
/// [`SysConfigIncludeError::NestedStringInclude`]), a canonicalisation failure
/// ([`SysConfigIncludeError::CanonicaliseFailed`]), or a chain that exceeds
/// the depth cap ([`SysConfigIncludeError::DepthLimitExceeded`]).
pub fn load_sys_config(path: &Path) -> Result<SysConfig, SysConfigIncludeError> {
    let abs = path
        .canonicalize()
        .map_err(|source| SysConfigIncludeError::CanonicaliseFailed {
            path: path.to_owned(),
            source,
        })?;
    let mut seen = HashSet::new();
    load_recursive(&abs, &mut seen, 0)
}

// ---------------------------------------------------------------------------
// Internal
// ---------------------------------------------------------------------------

fn load_recursive(
    path: &Path,
    seen: &mut HashSet<PathBuf>,
    depth: u32,
) -> Result<SysConfig, SysConfigIncludeError> {
    // Hard depth cap: guard against non-cyclical chains that are simply
    // unreasonably deep (e.g. a chain of 200 forwarding files).
    if depth > MAX_INCLUDE_DEPTH {
        return Err(SysConfigIncludeError::DepthLimitExceeded {
            path: path.to_owned(),
            limit: MAX_INCLUDE_DEPTH,
        });
    }

    // Cycle check: a path revisited on the *same* include chain is a cycle.
    if !seen.insert(path.to_owned()) {
        return Err(SysConfigIncludeError::CycleDetected {
            path: path.to_owned(),
        });
    }

    let bytes = std::fs::read(path).map_err(|source| SysConfigIncludeError::IncludeNotFound {
        path: path.to_owned(),
        source,
    })?;

    let parent_dir = path.parent().unwrap_or(Path::new("."));
    let entries = expand_entries(&bytes, path, parent_dir, seen, depth)?;

    // Cycle-set management: pop this path so siblings can include it without
    // triggering a false cycle. (A cycle is parent->child->...->parent, not
    // sibling->previously-visited-sibling.)
    seen.remove(path);

    Ok(SysConfig { entries })
}

/// Parse raw bytes and expand all include entries, returning a flat
/// `Vec<SysConfigEntry>` with no remaining `Include` entries.
fn expand_entries(
    bytes: &[u8],
    source_path: &Path,
    parent_dir: &Path,
    seen: &mut HashSet<PathBuf>,
    depth: u32,
) -> Result<Vec<SysConfigEntry>, SysConfigIncludeError> {
    // Parse to raw terms first so we can inspect each entry ourselves.
    let terms =
        erly_erl_term::parse_terms(bytes).map_err(|source| SysConfigIncludeError::ParseError {
            path: source_path.to_owned(),
            source,
        })?;

    let count = terms.len();
    if count > 1 {
        return Err(SysConfigIncludeError::TrailingTerm {
            path: source_path.to_owned(),
            count,
        });
    }

    let mut first = match terms.into_iter().next() {
        Some(t) => t,
        // Empty file is valid (OTP allows `[].`); treat as zero entries.
        None => return Ok(Vec::new()),
    };

    // The top-level term must be a proper list (or nil `[]`).
    let elements: Vec<Term> = match &mut first {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            std::mem::take(elements)
        }
        _ => {
            return Err(SysConfigIncludeError::NotAList {
                path: source_path.to_owned(),
            });
        }
    };

    let mut out: Vec<SysConfigEntry> = Vec::with_capacity(elements.len());

    for element in elements {
        match classify_entry(&element) {
            EntryKind::ConfigInclude(path_str) => {
                // {config, "path"} -- DREAM extension: recursive include.
                let include_path = resolve_include_path(parent_dir, &path_str);
                let abs = canonicalise_include(&include_path)?;
                let child = load_recursive(&abs, seen, depth + 1)?;
                out.extend(child.entries);
            }
            EntryKind::StringInclude(path_str) => {
                // OTP-style bare string include: "path.config".
                // OTP's check_conf_sys resolves the child one level and treats
                // nested string includes in the child as invalid. We mirror
                // that: recursively load but reject nested string includes by
                // using a fresh no-recurse load (parse_sys_config + resolved_with
                // with a one-level resolver that errors on nested includes).
                let include_path = resolve_include_path(parent_dir, &path_str);
                let abs = canonicalise_include(&include_path)?;
                let child_bytes = std::fs::read(&abs).map_err(|source| {
                    SysConfigIncludeError::IncludeNotFound {
                        path: abs.clone(),
                        source,
                    }
                })?;
                let child_cfg = parse_sys_config(&child_bytes).map_err(|source| {
                    SysConfigIncludeError::InvalidEntry {
                        path: abs.clone(),
                        source: Box::new(source),
                    }
                })?;
                // OTP: nested string includes in the child crash in merge_env;
                // surface a typed error rather than recursing.
                for entry in child_cfg.entries {
                    if let SysConfigEntry::Include { path: nested_path } = &entry {
                        return Err(SysConfigIncludeError::NestedStringInclude {
                            path: abs.clone(),
                            nested_path: nested_path.clone(),
                        });
                    }
                    out.push(entry);
                }
            }
            EntryKind::AppEntry => {
                // Standard {App, Env} entry -- round-trip through parse_sys_config
                // for proper structural validation.
                let rendered = erly_erl_term::print_term(&element);
                let as_list = format!("[{rendered}].");
                let single = parse_sys_config(as_list.as_bytes()).map_err(|source| {
                    SysConfigIncludeError::InvalidEntry {
                        path: source_path.to_owned(),
                        source: Box::new(source),
                    }
                })?;
                out.extend(single.entries);
            }
        }
    }

    Ok(out)
}

/// Classify a top-level `sys.config` list element.
enum EntryKind {
    /// `{config, "path"}`, DREAM recursive include.
    ConfigInclude(String),
    /// `"path"` (bare charlist), OTP-style include.
    StringInclude(String),
    /// Anything else (`{App, Env}` or an entry that will fail validation).
    AppEntry,
}

fn classify_entry(term: &Term) -> EntryKind {
    // {config, CharlistPath} ?
    if let Term::Tuple(elems) = term
        && elems.len() == 2
        && let Term::Atom(a) = &elems[0]
        && a.as_str() == "config"
        && let Some(path_str) = charlist_to_string(&elems[1])
    {
        return EntryKind::ConfigInclude(path_str);
    }

    // Bare charlist (OTP-style string include)?
    if let Some(path_str) = charlist_to_string(term) {
        return EntryKind::StringInclude(path_str);
    }

    EntryKind::AppEntry
}

/// Decode an Erlang charlist (proper list of non-negative integer codepoints)
/// to a Rust `String`. Returns `None` if the term is not a charlist, or if any
/// codepoint is not a valid Unicode scalar value.
fn charlist_to_string(term: &Term) -> Option<String> {
    let elements = match term {
        Term::Nil => return Some(String::new()),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements,
        _ => return None,
    };

    let mut out = String::with_capacity(elements.len());
    for elem in elements {
        let cp: u32 = match elem {
            Term::SmallInteger(b) => u32::from(*b),
            Term::Integer(i) if *i >= 0 => u32::try_from(*i).ok()?,
            _ => return None,
        };
        out.push(char::from_u32(cp)?);
    }
    Some(out)
}

/// Resolve an include path relative to the parent directory.
///
/// OTP removes an existing `.config` basename suffix and appends `.config`,
/// which makes the suffix optional without ever doubling it. If the resulting
/// path is absolute, it is used as-is. Otherwise it is joined onto the parent
/// directory.
fn resolve_include_path(parent_dir: &Path, include: &str) -> PathBuf {
    let normalized = if include.ends_with(".config") {
        include.to_owned()
    } else {
        format!("{include}.config")
    };
    let p = PathBuf::from(normalized);
    if p.is_absolute() {
        p
    } else {
        parent_dir.join(p)
    }
}

/// Canonicalise an include path, returning a structured error if it fails.
fn canonicalise_include(path: &Path) -> Result<PathBuf, SysConfigIncludeError> {
    path.canonicalize()
        .map_err(|source| SysConfigIncludeError::IncludeNotFound {
            path: path.to_owned(),
            source,
        })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    /// Write bytes to a temp file and return the path.
    fn write_temp(dir: &tempfile::TempDir, name: &str, content: &[u8]) -> PathBuf {
        let p = dir.path().join(name);
        let mut f = std::fs::File::create(&p).unwrap();
        f.write_all(content).unwrap();
        p
    }

    // -----------------------------------------------------------------------
    // Happy-path: {config, Path} include chaining
    // -----------------------------------------------------------------------

    #[test]
    fn config_tuple_include_inlines_child_entries() {
        // parent.config: [{config, "child.config"}].
        // child.config:  [{kernel, [{distributed, []}]}].
        let dir = tempfile::tempdir().unwrap();
        write_temp(&dir, "child.config", b"[{kernel, [{distributed, []}]}].");
        write_temp(&dir, "parent.config", b"[{config, \"child.config\"}].");
        let parent_path = dir.path().join("parent.config");
        let cfg = load_sys_config(&parent_path).expect("should load");
        let merged = cfg.merged_env();
        let kernel: erly_symbols::Atom = "kernel".parse().unwrap();
        assert!(
            merged.contains_key(&kernel),
            "kernel env must be present from child"
        );
    }

    #[test]
    fn config_tuple_include_appends_config_extension() {
        let dir = tempfile::tempdir().unwrap();
        write_temp(&dir, "child.config", b"[{kernel, [{distributed, []}]}].");
        write_temp(&dir, "parent.config", b"[{config, \"child\"}].");

        let cfg = load_sys_config(&dir.path().join("parent.config")).unwrap();
        let kernel: erly_symbols::Atom = "kernel".parse().unwrap();
        assert!(cfg.merged_env().contains_key(&kernel));
    }

    #[test]
    fn config_tuple_include_preserves_positional_order() {
        // parent: [{myapp, [{k, 1}]}, {config, "child.config"}].
        // child:  [{myapp, [{k, 2}]}].
        // child is after -> k=2 wins.
        let dir = tempfile::tempdir().unwrap();
        write_temp(&dir, "child.config", b"[{myapp, [{k, 2}]}].");
        write_temp(
            &dir,
            "parent.config",
            b"[{myapp, [{k, 1}]}, {config, \"child.config\"}].",
        );
        let cfg = load_sys_config(&dir.path().join("parent.config")).unwrap();
        let merged = cfg.merged_env();
        let myapp: erly_symbols::Atom = "myapp".parse().unwrap();
        let k: erly_symbols::Atom = "k".parse().unwrap();
        assert_eq!(
            merged.get(&myapp).and_then(|e| e.get(&k)),
            Some(&erly_etf::Term::SmallInteger(2)),
            "child entry (k=2) must win due to positional last-wins"
        );
    }

    #[test]
    fn config_tuple_include_multiple_levels() {
        // a.config: [{config, "b.config"}].
        // b.config: [{config, "c.config"}].
        // c.config: [{leaf, [{x, 99}]}].
        let dir = tempfile::tempdir().unwrap();
        write_temp(&dir, "c.config", b"[{leaf, [{x, 99}]}].");
        write_temp(&dir, "b.config", b"[{config, \"c.config\"}].");
        write_temp(&dir, "a.config", b"[{config, \"b.config\"}].");
        let cfg = load_sys_config(&dir.path().join("a.config")).unwrap();
        let merged = cfg.merged_env();
        let leaf: erly_symbols::Atom = "leaf".parse().unwrap();
        assert!(
            merged.contains_key(&leaf),
            "three-level deep include must resolve"
        );
    }

    // -----------------------------------------------------------------------
    // Error cases
    // -----------------------------------------------------------------------

    #[test]
    fn cycle_detection_parent_includes_child_includes_parent() {
        // a.config: [{config, "b.config"}].
        // b.config: [{config, "a.config"}].
        let dir = tempfile::tempdir().unwrap();
        // Write placeholder; overwrite after we know both paths.
        write_temp(&dir, "a.config", b"[{config, \"b.config\"}].");
        write_temp(&dir, "b.config", b"[{config, \"a.config\"}].");
        let err = load_sys_config(&dir.path().join("a.config")).unwrap_err();
        assert!(
            matches!(err, SysConfigIncludeError::CycleDetected { .. }),
            "cycle a->b->a must be detected, got: {err}"
        );
    }

    #[test]
    fn missing_include_returns_include_not_found() {
        let dir = tempfile::tempdir().unwrap();
        write_temp(
            &dir,
            "parent.config",
            b"[{config, \"nonexistent.config\"}].",
        );
        let err = load_sys_config(&dir.path().join("parent.config")).unwrap_err();
        assert!(
            matches!(err, SysConfigIncludeError::IncludeNotFound { .. }),
            "missing include must be IncludeNotFound, got: {err}"
        );
    }

    #[test]
    fn missing_root_returns_include_not_found_or_canonicalise_failed() {
        let err = load_sys_config(Path::new("/nonexistent/path/sys.config")).unwrap_err();
        // Canonicalise fails before we even attempt to read.
        assert!(
            matches!(
                err,
                SysConfigIncludeError::CanonicaliseFailed { .. }
                    | SysConfigIncludeError::IncludeNotFound { .. }
            ),
            "nonexistent root must fail with CanonicaliseFailed or IncludeNotFound, got: {err}"
        );
    }

    #[test]
    fn otp_string_include_works() {
        // OTP-style: parent uses a bare string include "child.config".
        let dir = tempfile::tempdir().unwrap();
        write_temp(&dir, "child.config", b"[{sasl, [{errlog_type, all}]}].");
        write_temp(&dir, "parent.config", b"[{kernel, []}, \"child.config\"].");
        let cfg = load_sys_config(&dir.path().join("parent.config")).unwrap();
        let merged = cfg.merged_env();
        let sasl: erly_symbols::Atom = "sasl".parse().unwrap();
        assert!(
            merged.contains_key(&sasl),
            "OTP string-include must inline child entries"
        );
    }

    #[test]
    fn otp_string_include_appends_config_extension() {
        let dir = tempfile::tempdir().unwrap();
        write_temp(&dir, "child.config", b"[{sasl, [{errlog_type, all}]}].");
        write_temp(&dir, "parent.config", b"[\"child\"].");

        let cfg = load_sys_config(&dir.path().join("parent.config")).unwrap();
        let sasl: erly_symbols::Atom = "sasl".parse().unwrap();
        assert!(cfg.merged_env().contains_key(&sasl));
    }

    #[test]
    fn nested_string_include_error_preserves_nested_path() {
        let dir = tempfile::tempdir().unwrap();
        write_temp(&dir, "child.config", b"[\"grandchild\"].");
        write_temp(&dir, "parent.config", b"[\"child\"].");

        let err = load_sys_config(&dir.path().join("parent.config")).unwrap_err();
        match &err {
            SysConfigIncludeError::NestedStringInclude { path, nested_path } => {
                assert_eq!(path, &dir.path().join("child.config"));
                assert_eq!(nested_path, "grandchild");
            }
            other => panic!("expected nested string include error, got {other:?}"),
        }
        assert!(err.to_string().contains("grandchild"));
    }

    #[test]
    fn empty_config_returns_empty_entries() {
        let dir = tempfile::tempdir().unwrap();
        write_temp(&dir, "empty.config", b"[].");
        let cfg = load_sys_config(&dir.path().join("empty.config")).unwrap();
        assert!(cfg.entries.is_empty(), "empty config must yield no entries");
    }

    #[test]
    fn empty_list_entry_is_an_invalid_empty_string_include() {
        let dir = tempfile::tempdir().unwrap();
        write_temp(&dir, "sys.config", b"[[]].");
        let err = load_sys_config(&dir.path().join("sys.config")).unwrap_err();
        assert!(
            matches!(err, SysConfigIncludeError::IncludeNotFound { .. }),
            "an empty list entry must be treated as an empty filename include, got: {err}"
        );
    }

    #[test]
    fn sibling_includes_do_not_trigger_false_cycle() {
        // a.config: [{config, "b.config"}, {config, "b.config"}].
        // This should NOT cycle -- re-including a sibling is odd but legal.
        // (OTP doesn't deduplicate -- it just last-wins the env.)
        let dir = tempfile::tempdir().unwrap();
        write_temp(&dir, "b.config", b"[{myapp, [{x, 1}]}].");
        write_temp(
            &dir,
            "a.config",
            b"[{config, \"b.config\"}, {config, \"b.config\"}].",
        );
        // Should NOT error -- siblings are popped from the seen set after load.
        let result = load_sys_config(&dir.path().join("a.config"));
        assert!(result.is_ok(), "sibling re-include must not be a cycle");
    }

    // -----------------------------------------------------------------------
    // Per-task acceptance tests
    // -----------------------------------------------------------------------

    /// Include-first, then an explicit per-app entry: the per-app entry (later
    /// in source order) must beat the included value.
    ///
    /// This mirrors OTP's `check_conf_sys/4` last-write-wins semantics:
    /// `merge_env(SysEnv, NewEntry)` keeps Env2 (the new entry) on conflict,
    /// so the later position always wins.
    ///
    /// OTP source: application_controller.erl check_conf_sys/4 lines 1982-2005;
    /// merge_env/2 lines 1719-1731 (lib/kernel/src/application_controller.erl).
    #[test]
    fn per_app_entry_after_include_overrides_include() {
        // base.config:
        //   [{config, "defaults.config"}, {kernel, [{logger_level, info}]}].
        // defaults.config:
        //   [{kernel, [{logger_level, warning}]}].
        //
        // The explicit {kernel, [{logger_level, info}]} comes *after* the
        // include, so it must win: logger_level = info.
        let dir = tempfile::tempdir().unwrap();
        write_temp(
            &dir,
            "defaults.config",
            b"[{kernel, [{logger_level, warning}]}].",
        );
        write_temp(
            &dir,
            "base.config",
            b"[{config, \"defaults.config\"}, {kernel, [{logger_level, info}]}].",
        );
        let cfg = load_sys_config(&dir.path().join("base.config")).unwrap();
        let merged = cfg.merged_env();
        let kernel: erly_symbols::Atom = "kernel".parse().unwrap();
        let logger_level: erly_symbols::Atom = "logger_level".parse().unwrap();
        let got = merged
            .get(&kernel)
            .and_then(|e| e.get(&logger_level))
            .expect("kernel.logger_level must be present");
        // The per-app entry (info) follows the include (warning) -> info wins.
        assert_eq!(
            got,
            &erly_etf::Term::Atom("info".parse().unwrap()),
            "per-app entry after include must override the include value"
        );
    }

    /// A non-cyclical include chain exactly one level deeper than MAX_INCLUDE_DEPTH
    /// must return DepthLimitExceeded, not a stack overflow.
    ///
    /// We build a chain of (MAX_INCLUDE_DEPTH + 2) files: root -> 0 -> 1 -> ...
    /// -> MAX_INCLUDE_DEPTH -> (MAX_INCLUDE_DEPTH + 1). The last hop exceeds the
    /// cap.
    #[test]
    fn depth_limit_triggers_honest_error_not_stack_overflow() {
        let dir = tempfile::tempdir().unwrap();
        let limit = MAX_INCLUDE_DEPTH;
        // Build a linear chain: file N includes file N+1, leaf is a leaf config.
        // We need limit+2 files so that the load of file (limit+1) triggers the cap.
        // Depth at root call = 0. Each {config,...} match recurses at depth+1.
        // So depth=0 loads file 0, depth=1 loads file 1, ..., depth=limit loads
        // file `limit`, depth=limit+1 would load file `limit+1` but the guard
        // fires first.
        let leaf_name = format!("level_{}.config", limit + 1);
        write_temp(&dir, &leaf_name, b"[{leaf, [{x, 1}]}].");
        for n in (0..=limit).rev() {
            let next = format!("level_{}.config", n + 1);
            let content = format!("[{{config, \"{}\"}}].", next);
            write_temp(&dir, &format!("level_{n}.config"), content.as_bytes());
        }
        // Root includes level_0, which starts the chain.
        write_temp(&dir, "root.config", b"[{config, \"level_0.config\"}].");
        let err = load_sys_config(&dir.path().join("root.config")).unwrap_err();
        assert!(
            matches!(err, SysConfigIncludeError::DepthLimitExceeded { limit: l, .. } if l == MAX_INCLUDE_DEPTH),
            "chain exceeding MAX_INCLUDE_DEPTH must return DepthLimitExceeded, got: {err}"
        );
    }
}
