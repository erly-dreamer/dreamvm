//! `sys.config` / `app.config` parser and typed model.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use erly_etf::{BigInt, Sign, Term};
use erly_symbols::Atom;
use thiserror::Error;

/// One `sys.config` / `app.config` file's content.
///
/// The top-level list has two kinds of entries (per
/// `application_controller:check_conf_sys/4`): per-app environments and
/// include-file directives. Both are surfaced; resolving includes
/// requires I/O the crate does not perform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SysConfig {
    /// Top-level entries in source order.
    pub entries: Vec<SysConfigEntry>,
}

/// One top-level entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SysConfigEntry {
    /// `{AppName, [{Key, Value}, ...]}`.
    App {
        /// The application name atom.
        name: Atom,
        /// Per-app environment as `(Key, Value)` pairs in source order.
        env: Vec<(Atom, Term)>,
    },
    /// A string-literal include directive. The raw path is surfaced;
    /// resolving it against the filesystem is the caller's job (the
    /// crate performs no I/O). Use [`SysConfig::resolved_with`] to
    /// flatten includes via a caller-supplied resolver.
    Include {
        /// The include path, decoded from the originating Erlang
        /// string (list-of-integers) into Rust UTF-8. List elements
        /// outside the valid Unicode scalar value range (surrogates in
        /// `0xD800..=0xDFFF`, values above `0x10FFFF`) cause
        /// [`SysConfigError::InvalidIncludeCodepoint`].
        path: String,
    },
}

/// The file a `-config` operand names: the operand with `.config` appended
/// unless it already ends that way.
///
/// The suffix is literal text rather than a file extension, so `app.prod`
/// names `app.prod.config`.
pub fn otp_config_path_os(operand: &OsStr) -> PathBuf {
    let mut path = operand.to_os_string();
    if !operand.as_encoded_bytes().ends_with(b".config") {
        path.push(".config");
    }
    path.into()
}

/// `path` without a literal `.config` suffix, as `RELEASE_SYS_CONFIG` and
/// `-config` spell it.
pub fn strip_otp_config_suffix(path: &Path) -> PathBuf {
    if !path.as_os_str().as_encoded_bytes().ends_with(b".config") {
        path.to_path_buf()
    } else if path.extension().is_some() {
        path.with_extension("")
    } else {
        // The whole file name is `.config`.
        path.with_file_name("")
    }
}

/// Whether OTP expands the include entries of the configuration file `path`.
/// `application_controller` does so only for a file named `sys.config`.
pub fn sys_config_allows_includes(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name == "sys.config" || name == "sys")
}

/// Where a `sys.config` stopped parsing, and why, without any of its content.
///
/// A configuration file holds secrets, and a syntax error can be reported well
/// away from the one that caused it, so no part of the text is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("parse error at {line}:{col}: {problem}{}", .expected.map_or(String::new(), |e| format!(", expected {e}")))]
pub struct RedactedSysConfigError {
    /// 1-based line.
    pub line: u32,
    /// 1-based character column.
    pub col: u32,
    /// What kind of mistake the parser found.
    pub problem: &'static str,
    /// What the grammar allows there, when the parser knows.
    pub expected: Option<&'static str>,
}

impl From<erly_etf::consult::ParseError> for RedactedSysConfigError {
    fn from(error: erly_etf::consult::ParseError) -> Self {
        use erly_etf::consult::ParseErrorKind as Kind;

        let (problem, expected) = match error.kind {
            Kind::EmptyInput => ("empty input", None),
            Kind::UnexpectedEndOfInput { expected } => ("unexpected end of input", Some(expected)),
            Kind::UnexpectedToken { expected, .. } => ("unexpected token", Some(expected)),
            Kind::UnterminatedString => ("unterminated string literal", None),
            Kind::UnterminatedAtom => ("unterminated atom literal", None),
            Kind::UnterminatedBinary => ("unterminated binary literal", None),
            Kind::BadCharEscape { .. }
            | Kind::BadStringEscape { .. }
            | Kind::BadAtomEscape { .. } => ("bad escape sequence", None),
            Kind::BadInteger { .. } => ("bad integer", None),
            Kind::BadFloat { .. } => ("bad float", None),
            Kind::BadBinarySegment { .. } => ("bad binary segment", None),
            Kind::BinarySegmentTooLarge { .. } => ("binary segment too large", None),
            Kind::UnsupportedSyntax { .. } => ("unsupported syntax", Some("a literal term")),
            Kind::TrailingContent => ("trailing content after period", None),
            Kind::InvalidUtf8 { .. } => ("invalid UTF-8", None),
            _ => ("invalid term", None),
        };
        Self {
            line: error.line,
            col: error.col,
            problem,
            expected,
        }
    }
}

/// The kind and size of `term`, such as `tuple of 3`, with none of its content.
pub fn describe_redacted_term(term: &Term) -> String {
    let kind = term_kind(term);
    match term {
        Term::Tuple(elements) => format!("{kind} of {}", elements.len()),
        Term::List { elements, .. } => format!("{kind} of {}", elements.len()),
        Term::Map(pairs) => format!("{kind} of {}", pairs.len()),
        _ => kind.to_owned(),
    }
}

/// `sys.config` parse / validation error. No variant repeats a configured value.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SysConfigError {
    /// The underlying Erlang term parse failed.
    #[error("{0}")]
    Parse(RedactedSysConfigError),
    /// The file contained zero terms. OTP's reader takes the first
    /// term as the config; an empty file is a structural error.
    #[error("sys.config file is empty (no terms)")]
    Empty,
    /// The file contained more than one term. OTP's
    /// `application_controller:scan_file/1` asserts that input
    /// after the first term contains only whitespace and comments.
    #[error("sys.config file contains {count} terms; exactly 1 is required")]
    TrailingTerm {
        /// Number of terms parsed (always >= 2 when this error fires).
        count: usize,
    },
    /// The first term was not a list.
    #[error("top-level term is not a list (got: {kind})")]
    NotAList {
        /// Kind name of the offending term (`atom`, `tuple`, ...).
        kind: &'static str,
    },
    /// A top-level list element that is neither `{App, Env}` nor a file name.
    #[error("invalid config entry ({shape})")]
    InvalidEntry {
        /// What the element is, from [`describe_redacted_term`].
        shape: String,
    },
    /// A repeated application in an included file, or a repeated key.
    #[error("duplicate {kind} (entry {position} of its list)")]
    DuplicateEntry {
        /// `application` or `key`.
        kind: &'static str,
        /// 1-based position of the repetition in its list.
        position: usize,
    },
    /// The first element of a top-level 2-tuple was not an atom.
    #[error("entry's first element is not an atom (got: {kind})")]
    AppNameNotAtom {
        /// Kind name of the offending element.
        kind: &'static str,
    },
    /// The second element was not a proper list of `{Key, Value}`
    /// 2-tuples.
    #[error("entry's second element is not a proper proplist")]
    EnvNotProplist,
    /// A proplist key was not an atom.
    #[error("proplist key is not an atom (got: {kind})")]
    KeyNotAtom {
        /// Kind name of the offending key.
        kind: &'static str,
    },
    /// An include-path string element was not a valid Unicode codepoint
    /// (negative, a UTF-16 surrogate, or a value above `0x10FFFF`).
    #[error("include path element {position} is not a Unicode codepoint")]
    InvalidIncludeCodepoint {
        /// 1-based position of the element in the list.
        position: usize,
    },
}

impl SysConfig {
    /// Apply OTP's merge across all `App` entries.
    ///
    /// Includes are skipped (resolving them requires I/O). Across `App`
    /// entries with the same name, the merge follows
    /// `application_controller:merge_app_env/2` and
    /// `get_env_key/2`:
    /// env2's value wins when a key is present in both; keys absent
    /// from env2 carry through from env1; keys present only in env2
    /// appear at the front of the merged proplist. Duplicate keys
    /// within a single `App` entry's env are preserved per OTP's
    /// tail-recursive accumulator semantics. The returned `BTreeMap`'s
    /// value is `get_value(K, MergedList)` equivalent: first
    /// occurrence in the merged proplist wins.
    ///
    /// The returned `BTreeMap` orders applications alphabetically
    /// by `AppName` (and per-app keys alphabetically as well).
    /// Source order is preserved by `SysConfig::entries`; the merged
    /// view sorts. Callers that need source order should fold over
    /// `self.entries` directly.
    pub fn merged_env(&self) -> BTreeMap<Atom, BTreeMap<Atom, Term>> {
        let mut per_app: BTreeMap<&Atom, Vec<(&Atom, &Term)>> = BTreeMap::new();
        for entry in &self.entries {
            if let SysConfigEntry::App { name, env } = entry {
                let existing = per_app.entry(name).or_default();
                *existing = merge_app_env(std::mem::take(existing), env);
            }
        }
        let mut out = BTreeMap::new();
        for (app, env_list) in per_app {
            let mut view: BTreeMap<Atom, Term> = BTreeMap::new();
            for (k, v) in env_list {
                // First-occurrence wins, matching proplists:get_value semantics.
                view.entry(k.clone()).or_insert_with(|| v.clone());
            }
            out.insert(app.clone(), view);
        }
        out
    }

    /// Iterator over top-level include directives in source order.
    pub fn includes(&self) -> impl Iterator<Item = &str> + '_ {
        self.entries.iter().filter_map(|e| match e {
            SysConfigEntry::Include { path } => Some(path.as_str()),
            _ => None,
        })
    }
}

/// Error returned by [`SysConfig::resolved_with`].
///
/// Parameterised by `E`, the error type of the caller-supplied resolver
/// closure. An include is named by its 1-based position among the root file's
/// includes, since a configured path can itself be a secret. `E` is shown as
/// is, so it should not repeat the path either.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError<E> {
    /// The caller-supplied resolver failed to produce the included file.
    Resolve {
        /// Which include failed.
        include: usize,
        /// The resolver's own error.
        source: E,
    },
    /// The root or included config did not parse or validate as a `sys.config`.
    Parse {
        /// Which include failed, or `None` for the root file.
        include: Option<usize>,
        /// The parse or validation error.
        source: Box<SysConfigError>,
    },
    /// An included file itself contained an include directive.
    ///
    /// OTP's `merge_env/2` has no clause for a string element in an
    /// included file's top-level list, so nested includes would crash
    /// with `function_clause`. This variant surfaces the shape as a
    /// typed error rather than recursing or silently dropping.
    NestedInclude {
        /// Which include has one of its own.
        include: usize,
    },
}

impl<E: std::fmt::Display> std::fmt::Display for ResolveError<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResolveError::Resolve { include, source } => {
                write!(f, "cannot read included file {include}: {source}")
            }
            ResolveError::Parse {
                include: Some(include),
                source,
            } => write!(f, "included file {include}: {source}"),
            ResolveError::Parse {
                include: None,
                source,
            } => write!(f, "{source}"),
            ResolveError::NestedInclude { include } => write!(
                f,
                "included file {include} contains a nested include directive \
                 (OTP does not support nested includes)"
            ),
        }
    }
}

impl<E> std::error::Error for ResolveError<E>
where
    E: std::error::Error + 'static,
{
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ResolveError::Resolve { source, .. } => Some(source),
            ResolveError::Parse { source, .. } => Some(source.as_ref()),
            ResolveError::NestedInclude { .. } => None,
        }
    }
}

impl SysConfig {
    /// Resolve all `Include` entries using a caller-supplied resolver, returning
    /// a new `SysConfig` with no `Include` entries remaining.
    ///
    /// Root app entries are applied individually. Each included file is
    /// applied as one group at its source position. As in OTP, an environment
    /// group with duplicate keys, or an include group with duplicate apps, is
    /// rejected. Nested includes are rejected.
    ///
    /// Use [`SysConfig::merged_env`] on the result for the last-wins lookup
    /// view. The resolver owns filesystem access and relative-path handling.
    pub fn resolved_with<F, E>(self, mut resolver: F) -> Result<SysConfig, ResolveError<E>>
    where
        F: FnMut(&str) -> Result<Vec<u8>, E>,
    {
        let mut entries: Vec<SysConfigEntry> = Vec::with_capacity(self.entries.len());
        let mut include = 0;
        for entry in self.entries {
            let path = match entry {
                SysConfigEntry::App { ref env, .. } => {
                    validate_env(env).map_err(|source| ResolveError::Parse {
                        include: None,
                        source: Box::new(source),
                    })?;
                    entries.push(entry);
                    continue;
                }
                SysConfigEntry::Include { path } => path,
            };
            include += 1;
            let invalid = |source| ResolveError::Parse {
                include: Some(include),
                source: Box::new(source),
            };
            let bytes =
                resolver(&path).map_err(|source| ResolveError::Resolve { include, source })?;
            let included = parse_sys_config(&bytes).map_err(invalid)?;
            // OTP pairs at most one incoming row with each existing row.
            // The multiplicity of a duplicate can never decrease on a merge.
            // Validate the whole include before projecting it to root entries.
            let mut names = HashSet::new();
            for (index, entry) in included.entries.iter().enumerate() {
                let SysConfigEntry::App { name, env } = entry else {
                    return Err(ResolveError::NestedInclude { include });
                };
                let checked = if names.insert(name) {
                    validate_env(env)
                } else {
                    Err(SysConfigError::DuplicateEntry {
                        kind: "application",
                        position: index + 1,
                    })
                };
                checked.map_err(invalid)?;
            }
            entries.extend(included.entries);
        }
        Ok(SysConfig { entries })
    }
}

fn validate_env(env: &[(Atom, Term)]) -> Result<(), SysConfigError> {
    let mut keys = HashSet::new();
    for (index, (key, _)) in env.iter().enumerate() {
        if !keys.insert(key) {
            return Err(SysConfigError::DuplicateEntry {
                kind: "key",
                position: index + 1,
            });
        }
    }
    Ok(())
}

/// Render a `SysConfig` back to bytes that [`parse_sys_config`] accepts.
///
/// The rendered form is structurally equivalent for canonical,
/// parser-producible values supported by the consult printer:
/// `parse_sys_config(render_sys_config(&cfg).as_bytes()) == Ok(cfg)`.
/// It is not byte-for-byte equal to any specific OTP input. Whitespace
/// and comments are not preserved. Atom quoting follows `erly-symbols`'
/// canonical rules; include paths are re-encoded as Erlang charlist strings.
pub fn render_sys_config(config: &SysConfig) -> String {
    let mut out = String::new();
    out.push('[');
    for (i, entry) in config.entries.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        match entry {
            SysConfigEntry::App { name, env } => {
                out.push('{');
                erly_symbols::push_atom_name(&mut out, name.as_str());
                out.push_str(",[");
                for (j, (key, val)) in env.iter().enumerate() {
                    if j > 0 {
                        out.push(',');
                    }
                    out.push('{');
                    erly_symbols::push_atom_name(&mut out, key.as_str());
                    out.push(',');
                    out.push_str(&erly_etf::consult::print_term(val));
                    out.push('}');
                }
                out.push_str("]}");
            }
            SysConfigEntry::Include { path } => {
                // Encode the path as an Erlang charlist (list of codepoints).
                // This always parses back to the same charlist regardless of
                // whether the path contains characters outside printable ASCII.
                // No shape heuristic is involved. The env-value emitter elsewhere
                // uses print_term's charlist heuristic; include paths bypass it
                // because they go through this manual integer-list emitter.
                out.push('[');
                for (j, ch) in path.chars().enumerate() {
                    if j > 0 {
                        out.push(',');
                    }
                    write!(&mut out, "{}", ch as u32).expect("String writes are infallible");
                }
                out.push(']');
            }
        }
    }
    out.push_str("].");
    out
}

/// Parse a `sys.config` / `app.config` file into a typed [`SysConfig`].
///
/// Total over the input shape; never panics. Errors are recoverable
/// (typed [`SysConfigError`]).
///
/// Source defaults to UTF-8 and can declare Latin-1 in a comment on
/// either of the first two lines, following OTP's encoding rules.
/// The file must contain one list followed by a period. A second valid
/// term yields [`SysConfigError::TrailingTerm`].
pub fn parse_sys_config(bytes: &[u8]) -> Result<SysConfig, SysConfigError> {
    let terms = erly_etf::consult::parse_terms_from_binary(bytes)
        .map_err(|error| SysConfigError::Parse(error.into()))?;
    let count = terms.len();
    if count > 1 {
        return Err(SysConfigError::TrailingTerm { count });
    }
    let mut first = terms.into_iter().next().ok_or(SysConfigError::Empty)?;
    let elements = match &mut first {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            std::mem::take(elements)
        }
        _ => {
            return Err(SysConfigError::NotAList {
                kind: term_kind(&first),
            });
        }
    };
    let mut entries: Vec<SysConfigEntry> = Vec::with_capacity(elements.len());
    for term in elements {
        entries.push(parse_entry(term)?);
    }
    Ok(SysConfig { entries })
}

fn parse_entry(mut term: Term) -> Result<SysConfigEntry, SysConfigError> {
    // 2-tuple shape: `{AppName, EnvList}`.
    //
    // Matched through `&mut` so `parse_env_list` can move each env value
    // out of the parsed term instead of deep-copying it. Values here are
    // arbitrary user data from `sys.config` -- nested tuples, maps,
    // lists, binaries -- so the copy was a real one, once per key.
    if let Term::Tuple(elems) = &mut term
        && elems.len() == 2
    {
        let name = match &elems[0] {
            Term::Atom(a) => a.clone(),
            other => {
                return Err(SysConfigError::AppNameNotAtom {
                    kind: term_kind(other),
                });
            }
        };
        let env = parse_env_list(&mut elems[1])?;
        return Ok(SysConfigEntry::App { name, env });
    }
    // String / list shape: include directive.
    match string_to_utf8(&term) {
        Ok(Some(path)) => return Ok(SysConfigEntry::Include { path }),
        Ok(None) => {}
        Err(position) => return Err(SysConfigError::InvalidIncludeCodepoint { position }),
    }
    Err(SysConfigError::InvalidEntry {
        shape: describe_redacted_term(&term),
    })
}

fn parse_env_list(term: &mut Term) -> Result<Vec<(Atom, Term)>, SysConfigError> {
    let elements = list_elements_mut(term).ok_or(SysConfigError::EnvNotProplist)?;
    let mut env = Vec::with_capacity(elements.len());
    for element in elements {
        let Term::Tuple(pair) = element else {
            return Err(SysConfigError::EnvNotProplist);
        };
        if pair.len() != 2 {
            return Err(SysConfigError::EnvNotProplist);
        }
        let key = match &pair[0] {
            Term::Atom(a) => a.clone(),
            other => {
                return Err(SysConfigError::KeyNotAtom {
                    kind: term_kind(other),
                });
            }
        };
        // `Term` implements `Drop`, so the value cannot be moved out of
        // the tuple by pattern. Swapping in `Nil` moves it out with no
        // copy; the tuple is discarded with the rest of the parsed term
        // as soon as this function returns.
        let value = std::mem::replace(&mut pair[1], Term::Nil);
        env.push((key, value));
    }
    Ok(env)
}

/// Mirrors `application_controller:merge_app_env/2`.
///
/// For each `{Key, Val}` in `env1`:
/// - If `Key` is present in `env2`, take `env2`'s value (and remove that entry
///   from `env2` via `get_env_key/2`'s first-match removal semantics). OTP
///   orders the remainder as the matched element's tail followed by the
///   reversed prefix.
/// - Otherwise carry `Val` from `env1`.
///
/// The result is `remaining_env2 ++ reversed(res)`, matching the Erlang
/// accumulator pattern. `proplists:get_value(K, result)` returns the value of
/// the first occurrence, which is the semantics the caller's final
/// `view.entry(k).or_insert(v)` loop relies on.
fn merge_app_env<'a>(
    env1: Vec<(&'a Atom, &'a Term)>,
    env2: &'a [(Atom, Term)],
) -> Vec<(&'a Atom, &'a Term)> {
    let mut merged = Vec::with_capacity(env1.len() + env2.len());
    merged.extend(env2.iter().map(|(key, value)| (key, value)));
    let mut remaining_len = merged.len();

    for (key, val) in env1 {
        if let Some(pos) = merged[..remaining_len]
            .iter()
            .position(|&(candidate, _)| candidate == key)
        {
            let (_, new_val) = merged.remove(pos);
            remaining_len -= 1;

            // OTP's get_env_key/2 accumulates the prefix in reverse, then
            // returns Tail ++ ReversedPrefix. Reorder the unmatched prefix
            // in place before appending the selected value to Res.
            merged[..remaining_len].rotate_left(pos);
            merged[remaining_len - pos..remaining_len].reverse();
            merged.push((key, new_val));
        } else {
            merged.push((key, val));
        }
    }

    // OTP prepends each env1 result to Res. Entries were appended here, so
    // reverse only that suffix while retaining the remaining env2 order.
    merged[remaining_len..].reverse();
    merged
}

/// If `term` is a proper list, return its elements. Otherwise `None`.
fn list_elements(term: &Term) -> Option<&[Term]> {
    match term {
        Term::Nil => Some(&[]),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => Some(elements),
        _ => None,
    }
}

/// [`list_elements`] through a mutable borrow, so a caller can move
/// values out of the elements instead of cloning them.
fn list_elements_mut(term: &mut Term) -> Option<&mut [Term]> {
    match term {
        Term::Nil => Some(&mut []),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => Some(elements),
        _ => None,
    }
}

/// If `term` is a proper list of small-integer codepoints (an Erlang
/// string), decode to UTF-8.
///
/// Returns:
/// - `Ok(None)` if `term` is not a proper list, or contains a
///   non-integer element (i.e. it is not an Erlang string at all).
/// - `Ok(Some(s))` on successful decode.
/// - `Err(position)` if the element at that 1-based position is an integer
///   but not a valid Unicode scalar value. The caller maps this to a typed
///   error.
///
/// `Nil` and the empty proper list `[]` decode to an empty string.
/// OTP's `check_conf_sys/4` matches `is_list(File)`, so an empty
/// list passes the include-branch guard and OTP attempts to load it,
/// failing at `erl_prim_loader:read_file_info`. This parser matches
/// that shape: an empty path surfaces as `Include { path: "" }` and
/// the caller encounters the failure at resolution time.
fn string_to_utf8(term: &Term) -> Result<Option<String>, usize> {
    let Some(elements) = list_elements(term) else {
        return Ok(None);
    };
    let mut out = String::with_capacity(elements.len());
    for (index, elem) in elements.iter().enumerate() {
        let codepoint = match elem {
            Term::SmallInteger(b) => Some(u32::from(*b)),
            Term::Integer(i) => u32::try_from(*i).ok(),
            Term::BigInt(b) => bigint_codepoint(b),
            _ => return Ok(None),
        };
        out.push(codepoint.and_then(char::from_u32).ok_or(index + 1)?);
    }
    Ok(Some(out))
}

fn bigint_codepoint(bigint: &BigInt) -> Option<u32> {
    let mut bytes = [0; 4];
    bytes
        .get_mut(..bigint.digits.len())?
        .copy_from_slice(&bigint.digits);
    (bigint.sign == Sign::Positive).then_some(u32::from_le_bytes(bytes))
}

fn term_kind(term: &Term) -> &'static str {
    match term {
        Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_) => "integer",
        Term::Float(_) => "float",
        Term::Atom(_) => "atom",
        Term::Tuple(_) => "tuple",
        Term::Nil | Term::List { .. } => "list",
        Term::Binary(_) => "binary",
        Term::BitBinary(_) => "bit-binary",
        Term::Map(_) => "map",
        Term::NativeRecord(_) => "native-record",
        Term::Pid(_) => "pid",
        Term::Port(_) => "port",
        Term::Reference(_) => "reference",
        Term::Export(_) => "export",
        Term::NewFun(_) => "fun",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> Result<SysConfig, SysConfigError> {
        parse_sys_config(src.as_bytes())
    }

    fn assert_redacted(error: &dyn std::error::Error, source: &str) {
        let mut next = Some(error);
        while let Some(error) = next {
            let shown = format!("{error} {error:?}").to_lowercase();
            assert!(!shown.contains("hunter2"), "{source}\n{shown}");
            assert!(!shown.contains("471100815"), "{source}\n{shown}");
            next = error.source();
        }
    }

    #[test]
    fn errors_never_repeat_configured_values() {
        for source in [
            "[{app, [{password, \"hunter2\"} {x, 1}]}].",
            "[{app, [{password, hunter2 hunter2}]}].",
            "[{app, [{password, \"hunter2}]}].",
            "[{app, [{password, \"\\xZhunter2\"}]}].",
            "[{app, [{password, Hunter2}]}].\nhunter2",
            "[{app, [{password, 99#hunter2}]}].",
            "[{app, [{password, <<hunter2>>}]}].",
            "[hunter2].",
            "[{hunter2, \"hunter2\", hunter2}].",
            "[{\"hunter2\", []}].",
            "[{app, [hunter2]}].",
            "hunter2.",
            "[[97, 471100815]].",
            "[[97, 471100815471100815471100815]].",
        ] {
            let error = parse(source).expect_err(source);
            assert_redacted(&error, source);
            // So does an included file.
            let including = parse("[\"inc\"].").expect("parses");
            let error = including
                .resolved_with(|_| Ok::<_, std::io::Error>(source.as_bytes().to_vec()))
                .expect_err(source);
            assert_redacted(&error, source);
        }
        assert_eq!(
            parse("[{a, b, c}].").unwrap_err().to_string(),
            "invalid config entry (tuple of 3)"
        );
    }

    /// Include paths, application names and keys are configured values too.
    #[test]
    fn include_errors_never_repeat_configured_values() {
        let root = "[{app, []}, \"ok\", \"hunter2\"].";
        for (root, included, message) in [
            (root, None, "cannot read included file 2: gone"),
            (
                root,
                Some("hunter2."),
                "included file 2: top-level term is not a list (got: atom)",
            ),
            (
                root,
                Some("[\"hunter2\"]."),
                "included file 2 contains a nested include directive (OTP does not support \
                 nested includes)",
            ),
            (
                root,
                Some("[{hunter2, []}, {a, []}, {hunter2, []}]."),
                "included file 2: duplicate application (entry 3 of its list)",
            ),
            (
                "[{app, [{hunter2, 1}, {hunter2, 2}]}].",
                None,
                "duplicate key (entry 2 of its list)",
            ),
        ] {
            let error = parse(root)
                .expect("parses")
                .resolved_with(|path| match (path, included) {
                    ("ok", _) => Ok(b"[].".to_vec()),
                    (_, Some(included)) => Ok(included.as_bytes().to_vec()),
                    (_, None) => Err(std::io::Error::other("gone")),
                })
                .expect_err(root);
            assert_redacted(&error, root);
            assert_eq!(error.to_string(), message);
        }
    }

    #[test]
    fn config_suffix_is_literal_text() {
        for (operand, file, base) in [
            ("sys", "sys.config", "sys"),
            ("rel/app.prod", "rel/app.prod.config", "rel/app.prod"),
            ("sys.config", "sys.config", "sys"),
            ("sample.runtime", "sample.runtime.config", "sample.runtime"),
            ("a.config.config", "a.config.config", "a.config"),
        ] {
            let path = otp_config_path_os(OsStr::new(operand));
            assert_eq!(path, Path::new(file));
            assert_eq!(strip_otp_config_suffix(&path), Path::new(base));
        }
        assert_eq!(
            strip_otp_config_suffix(Path::new("app.prod")),
            Path::new("app.prod")
        );
        assert!(sys_config_allows_includes(Path::new("/rel/sys.config")));
        assert!(!sys_config_allows_includes(Path::new("/rel/app.config")));
        assert!(!sys_config_allows_includes(Path::new("/rel/my.sys.config")));
    }

    #[test]
    fn empty_list_yields_no_entries() {
        let cfg = parse("[].").expect("parses");
        assert!(cfg.entries.is_empty());
        assert!(cfg.merged_env().is_empty());
    }

    #[test]
    fn declared_latin1_preserves_config_values() {
        let cfg = parse_sys_config(
            b"% coding = LATIN-1\n[{demo,[{value,#{label=>\"caf\xe9\",bits=><<5:3>>}}]}].",
        )
        .unwrap();
        assert_eq!(
            cfg,
            parse("% coding: utf-8\n[{demo,[{value,#{label=>\"café\",bits=><<5:3>>}}]}].").unwrap()
        );
        assert_eq!(cfg, parse(&render_sys_config(&cfg)).unwrap());
        let valid_utf8_bytes = parse_sys_config(b"% coding: latin-1\n[\"\xc3\xa9\"].").unwrap();
        assert_eq!(valid_utf8_bytes.includes().next(), Some("\u{c3}\u{a9}"));
    }

    #[test]
    fn config_encoding_comment_can_extend_past_file_consult_scan() {
        let mut bytes = vec![b'%'];
        bytes.extend([b' '; 512]);
        bytes.extend(b"coding: latin-1\n[\"caf\xe9\"].");
        assert_eq!(
            parse_sys_config(&bytes).unwrap().includes().next(),
            Some("caf\u{e9}")
        );
    }

    #[test]
    fn latin1_syntax_error_keeps_its_source_line() {
        let error = parse_sys_config(b"% coding: latin-1\nxyz @.").unwrap_err();
        assert!(matches!(error, SysConfigError::Parse(error) if error.line == 2));
    }

    #[test]
    fn negative_include_codepoints_are_typed_errors() {
        for source in ["[[-1]].", "[[-18446744073709551616]]."] {
            assert!(matches!(
                parse(source),
                Err(SysConfigError::InvalidIncludeCodepoint { .. })
            ));
        }
    }

    #[test]
    fn resolution_rejects_repeated_keys_and_repeated_included_apps() {
        let resolve = |root, included: &[u8]| {
            parse(root)
                .unwrap()
                .resolved_with(|_| Ok::<_, std::convert::Infallible>(included.to_vec()))
        };
        assert!(resolve("[{demo,[{k,1},{k,2}]}].", b"[].").is_err());
        assert!(
            resolve(
                "[{demo,[]}, \"extra.config\"].",
                b"[{demo,[{k,1}]},{demo,[{k,2}]}]."
            )
            .is_err()
        );
        assert!(resolve("[{demo,[{k,1}]}, \"extra.config\"].", b"[{demo,[{k,2}]}].").is_ok());
    }

    #[test]
    fn empty_file_is_error() {
        let err = parse("").unwrap_err();
        assert!(matches!(err, SysConfigError::Empty));
    }

    #[test]
    fn single_app_with_env_pairs() {
        let cfg = parse("[{kernel, [{port, 8080}, {host, 'localhost'}]}].").expect("parses");
        assert_eq!(cfg.entries.len(), 1);
        let SysConfigEntry::App { name, env } = &cfg.entries[0] else {
            panic!("expected App entry");
        };
        assert_eq!(name.as_str(), "kernel");
        assert_eq!(env.len(), 2);
        assert_eq!(env[0].0.as_str(), "port");
        assert_eq!(env[1].0.as_str(), "host");
    }

    #[test]
    fn last_wins_merge_across_app_entries() {
        let cfg = parse(
            "[{myapp, [{port, 8080}, {host, 'h1'}]}, \
              {myapp, [{port, 9090}, {extra, true}]}].",
        )
        .expect("parses");
        let merged = cfg.merged_env();
        let myapp_atom: Atom = "myapp".parse().unwrap();
        let env = merged.get(&myapp_atom).expect("myapp present");
        let port_atom: Atom = "port".parse().unwrap();
        let host_atom: Atom = "host".parse().unwrap();
        let extra_atom: Atom = "extra".parse().unwrap();
        // 9090 is encoded as Term::Integer (above the SmallInteger 0..=255 range).
        assert_eq!(env.get(&port_atom), Some(&Term::Integer(9090)));
        assert!(env.get(&host_atom).is_some(), "host carried over");
        assert!(env.get(&extra_atom).is_some(), "extra added");
    }

    #[test]
    fn within_app_duplicate_keys_are_first_wins() {
        // OTP's application_controller stores the flat env list and resolves
        // via proplists:get_value, which returns the first match. merged_env
        // uses entry().or_insert_with() to match that first-wins behaviour.
        let cfg = parse("[{a, [{k, 1}, {k, 2}]}].").expect("parses");
        let env = cfg.merged_env();
        let a: Atom = "a".parse().unwrap();
        let k: Atom = "k".parse().unwrap();
        assert_eq!(env.get(&a).unwrap().get(&k), Some(&Term::SmallInteger(1)));
    }

    #[test]
    fn include_directive_surfaces_as_string() {
        let cfg = parse("[{kernel, []}, \"other.config\"].").expect("parses");
        assert_eq!(cfg.entries.len(), 2);
        let mut includes = cfg.includes();
        assert_eq!(includes.next(), Some("other.config"));
        assert!(includes.next().is_none());
    }

    #[test]
    fn render_include_emits_unicode_scalar_codepoints() {
        let cfg = SysConfig {
            entries: vec![SysConfigEntry::Include {
                path: "a/\u{00e9}/\u{6771}".to_owned(),
            }],
        };

        let rendered = render_sys_config(&cfg);

        assert_eq!(rendered, "[[97,47,233,47,26481]].");
        assert_eq!(
            parse_sys_config(rendered.as_bytes()).expect("rendered config parses"),
            cfg
        );
    }

    #[test]
    fn non_list_top_level_errors() {
        let err = parse("kernel.").unwrap_err();
        assert!(matches!(err, SysConfigError::NotAList { kind: "atom" }));
    }

    #[test]
    fn non_atom_app_name_errors() {
        let err = parse("[{42, []}].").unwrap_err();
        assert!(matches!(
            err,
            SysConfigError::AppNameNotAtom { kind: "integer" }
        ));
    }

    #[test]
    fn non_proplist_env_errors() {
        let err = parse("[{kernel, 1}].").unwrap_err();
        assert!(matches!(err, SysConfigError::EnvNotProplist));
    }

    #[test]
    fn proplist_with_non_atom_key_errors() {
        let err = parse("[{kernel, [{1, 2}]}].").unwrap_err();
        assert!(matches!(err, SysConfigError::KeyNotAtom { .. }));
    }

    #[test]
    fn three_tuple_at_top_level_is_invalid_entry() {
        let err = parse("[{a, b, c}].").unwrap_err();
        assert!(matches!(err, SysConfigError::InvalidEntry { .. }));
    }

    #[test]
    fn trailing_term_is_rejected() {
        // Two separate terms; OTP's scan_file/1 rejects this shape.
        let err = parse("[]. [].").unwrap_err();
        assert!(
            matches!(err, SysConfigError::TrailingTerm { count: 2 }),
            "expected TrailingTerm {{ count: 2 }}, got {err:?}"
        );
    }

    #[test]
    fn include_path_with_utf16_surrogate_is_typed_error() {
        // 0xD800 (55296) is a UTF-16 surrogate, not a valid Unicode
        // scalar value. OTP would write this as a list-of-integers;
        // we must surface a typed error rather than falling through to
        // InvalidEntry.
        let err = parse("[{kernel, []}, [55296]].").unwrap_err();
        assert!(
            matches!(err, SysConfigError::InvalidIncludeCodepoint { position: 1 }),
            "expected InvalidIncludeCodepoint, got {err:?}"
        );
    }

    #[test]
    fn include_path_with_above_unicode_limit_is_typed_error() {
        let err = parse("[{kernel, []}, [1114112]].").unwrap_err();
        assert!(
            matches!(err, SysConfigError::InvalidIncludeCodepoint { position: 1 }),
            "expected InvalidIncludeCodepoint, got {err:?}"
        );
    }

    #[test]
    fn include_path_with_bigint_codepoint_is_typed_error() {
        let err = parse("[{kernel, []}, [4294967296]].").unwrap_err();
        assert!(
            matches!(err, SysConfigError::InvalidIncludeCodepoint { position: 1 }),
            "expected InvalidIncludeCodepoint for oversized BigInt, got {err:?}"
        );
    }

    #[test]
    fn include_path_with_very_large_bigint_codepoint_is_typed_error() {
        let err = parse("[{kernel, []}, [18446744073709551616]].").unwrap_err();
        assert!(
            matches!(err, SysConfigError::InvalidIncludeCodepoint { position: 1 }),
            "expected InvalidIncludeCodepoint for very large BigInt, got {err:?}"
        );
    }

    #[test]
    fn improper_env_list_errors_as_env_not_proplist() {
        // `[1 | 2]` as an env value is an improper list; list_elements
        // rejects non-nil tails. The structural validator surfaces
        // EnvNotProplist.
        let err = parse("[{kernel, [1 | 2]}].").unwrap_err();
        assert!(
            matches!(err, SysConfigError::EnvNotProplist),
            "improper-list env value should surface EnvNotProplist, got {err:?}"
        );
    }

    #[test]
    fn binary_values_pass_through_unchanged() {
        // Binary values in env entries are accepted (Value::any per scope
        // doc). Use a literal `<<"hello">>`. The `erly_etf::consult` parser
        // accepts this shape and the validator forwards the Term verbatim.
        let cfg = parse("[{kernel, [{greeting, <<\"hello\">>}]}].").expect("parses");
        assert_eq!(cfg.entries.len(), 1);
        let merged = cfg.merged_env();
        let kernel: Atom = "kernel".parse().unwrap();
        let greeting: Atom = "greeting".parse().unwrap();
        let val = merged.get(&kernel).and_then(|env| env.get(&greeting));
        // The value must be a Term::Binary carrying the original bytes.
        match val {
            Some(erly_etf::Term::Binary(bytes)) => {
                assert_eq!(bytes.as_slice(), b"hello");
            }
            other => panic!("expected Term::Binary(b\"hello\"), got {other:?}"),
        }
    }

    /// Feeds two App entries for the same app where the first entry has
    /// duplicate keys `[{k,1},{k,2}]` and the second entry has `[{k,3}]`.
    /// OTP's `application_controller:merge_app_env/2` (`application_controller.erl:1744-1762`)
    /// processes env1=`[{k,1},{k,2}]` against env2=`[{k,3}]`:
    ///
    /// - `{k,1}` matches `{k,3}` in env2 -> take 3, remove from env2 -> `res=[{k,3}]`
    /// - `{k,2}` not in env2 -> `res=[{k,2},{k,3}]`
    /// - Final (`Env2 ++ Res` reversed): `[{k,2},{k,3}]`
    ///
    /// `proplists:get_value(k, [{k,2},{k,3}])` = 2.
    #[test]
    fn merged_env_duplicate_keys_within_entry_matches_otp_get_value() {
        // env1 = [{k,1},{k,2}] (two entries same key), env2 = [{k,3}]
        let cfg = parse("[{a, [{k, 1}, {k, 2}]}, {a, [{k, 3}]}].").expect("parses");
        let merged = cfg.merged_env();
        let a: Atom = "a".parse().unwrap();
        let k: Atom = "k".parse().unwrap();
        // OTP get_value semantics: first occurrence in merged proplist wins -> 2.
        assert_eq!(
            merged.get(&a).and_then(|env| env.get(&k)),
            Some(&Term::SmallInteger(2)),
            "duplicate-key merge: first occurrence in merged proplist must win (2, not 3)"
        );
    }

    #[test]
    fn merged_env_reverses_prefix_before_matched_override_like_otp() {
        // OTP's get_env_key/2 removes k from env2 and returns the tail
        // followed by the reversed prefix:
        //
        // [{a,1},{b,2},{k,3},{a,4}] -> [{a,4},{b,2},{a,1}]
        //
        // The first a therefore resolves to 4 after merge_app_env/2.
        let cfg = parse(
            "[{app, [{k, 0}]}, \
              {app, [{a, 1}, {b, 2}, {k, 3}, {a, 4}]}].",
        )
        .expect("parses");
        let merged = cfg.merged_env();
        let app: Atom = "app".parse().unwrap();
        let a: Atom = "a".parse().unwrap();
        let k: Atom = "k".parse().unwrap();
        let env = merged.get(&app).expect("app present");

        assert_eq!(env.get(&a), Some(&Term::SmallInteger(4)));
        assert_eq!(env.get(&k), Some(&Term::SmallInteger(3)));
    }

    #[test]
    fn merged_env_typical_two_app_merge_last_wins() {
        // Simple no-duplicates case: [{k,1}] merged with [{k,3}] -> 3 wins.
        let cfg = parse("[{a, [{k, 1}]}, {a, [{k, 3}]}].").expect("parses");
        let merged = cfg.merged_env();
        let a: Atom = "a".parse().unwrap();
        let k: Atom = "k".parse().unwrap();
        assert_eq!(
            merged.get(&a).and_then(|env| env.get(&k)),
            Some(&Term::SmallInteger(3)),
            "simple two-entry merge: later value (3) must win"
        );
    }

    #[test]
    fn bytes_that_fail_term_parse_surface_parse_error() {
        // An unclosed bracket is malformed Erlang source that `erly_etf::consult`
        // rejects before any structural validation. Verify that the error
        // surfaces as SysConfigError::Parse, not Empty or any other variant.
        let err = parse_sys_config(b"[{kernel, [").unwrap_err();
        assert!(
            matches!(err, SysConfigError::Parse(_)),
            "unclosed-bracket input must surface SysConfigError::Parse, got {err:?}"
        );
    }

    // ----- resolved_with tests -------------------------------------------

    #[test]
    fn resolved_with_single_include() {
        // Root: one App + one Include; resolved result has two App entries.
        let root = parse("[{kernel, [{k, 1}]}, \"extra.config\"].").expect("parses root");
        let included_bytes = b"[{myapp, [{m, 42}]}].";
        let resolved = root
            .resolved_with(|path| {
                assert_eq!(path, "extra.config");
                Ok::<_, std::convert::Infallible>(included_bytes.to_vec())
            })
            .expect("resolves");
        assert_eq!(resolved.entries.len(), 2);
        // No Include entries remain.
        assert!(
            resolved
                .entries
                .iter()
                .all(|e| matches!(e, SysConfigEntry::App { .. })),
            "resolved config must contain only App entries"
        );
        let merged = resolved.merged_env();
        let kernel: Atom = "kernel".parse().unwrap();
        let myapp: Atom = "myapp".parse().unwrap();
        assert!(merged.contains_key(&kernel), "kernel present");
        assert!(merged.contains_key(&myapp), "myapp present from include");
    }

    #[test]
    fn resolved_with_positional_last_wins_include_after_app() {
        // root: App{a, k=>1} then Include("x") containing App{a, k=>2}.
        // Include appears after the App, so the included value (k=>2) wins.
        let root = parse("[{a, [{k, 1}]}, \"x.config\"].").expect("parses root");
        let included_bytes = b"[{a, [{k, 2}]}].";
        let resolved = root
            .resolved_with(|_path| Ok::<_, std::convert::Infallible>(included_bytes.to_vec()))
            .expect("resolves");
        let merged = resolved.merged_env();
        let a: Atom = "a".parse().unwrap();
        let k: Atom = "k".parse().unwrap();
        // Included entry came later in the splice -> last-wins -> 2.
        assert_eq!(
            merged.get(&a).and_then(|env| env.get(&k)),
            Some(&Term::SmallInteger(2)),
            "include after app: included value (2) must win"
        );
    }

    #[test]
    fn resolved_with_positional_last_wins_include_before_app() {
        // root: Include("x") containing App{a, k=>2} then App{a, k=>1}.
        // Include appears before the App, so the App (k=>1) wins.
        let root = parse("[\"x.config\", {a, [{k, 1}]}].").expect("parses root");
        let included_bytes = b"[{a, [{k, 2}]}].";
        let resolved = root
            .resolved_with(|_path| Ok::<_, std::convert::Infallible>(included_bytes.to_vec()))
            .expect("resolves");
        let merged = resolved.merged_env();
        let a: Atom = "a".parse().unwrap();
        let k: Atom = "k".parse().unwrap();
        // Included entry came earlier in the splice -> root App (k=>1) wins.
        assert_eq!(
            merged.get(&a).and_then(|env| env.get(&k)),
            Some(&Term::SmallInteger(1)),
            "include before app: root app value (1) must win"
        );
    }

    #[test]
    fn resolved_with_resolver_error_propagates() {
        #[derive(Debug, PartialEq, Eq)]
        struct FakeIoError(String);
        impl std::fmt::Display for FakeIoError {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "io error: {}", self.0)
            }
        }
        impl std::error::Error for FakeIoError {}

        let root = parse("[\"missing.config\"].").expect("parses root");
        let err = root
            .resolved_with(|path| Err(FakeIoError(format!("file not found: {path}"))))
            .unwrap_err();
        match err {
            ResolveError::Resolve { include, source } => {
                assert_eq!(include, 1);
                assert_eq!(source.0, "file not found: missing.config");
            }
            other => panic!("expected ResolveError::Resolve, got {other:?}"),
        }
    }

    #[test]
    fn resolved_with_parse_error_propagates() {
        // Resolver returns bytes that do not parse as a sys.config.
        let root = parse("[{app, []}, \"bad.config\"].").expect("parses root");
        let malformed: &[u8] = b"not_a_list.";
        let err = root
            .resolved_with(|_path| Ok::<_, std::convert::Infallible>(malformed.to_vec()))
            .unwrap_err();
        match err {
            ResolveError::Parse { include, .. } => assert_eq!(include, Some(1)),
            other => panic!("expected ResolveError::Parse, got {other:?}"),
        }
    }

    #[test]
    fn resolved_with_nested_include_rejected() {
        // The included file itself has a string-include entry.
        // OTP's merge_env has no clause for strings; we surface this as
        // NestedInclude rather than recursing.
        let root = parse("[\"outer.config\"].").expect("parses root");
        // Included file contains another include string.
        let inner_bytes = b"[{app, []}, \"inner.config\"].";
        let err = root
            .resolved_with(|_path| Ok::<_, std::convert::Infallible>(inner_bytes.to_vec()))
            .unwrap_err();
        match err {
            ResolveError::NestedInclude { include } => assert_eq!(include, 1),
            other => panic!("expected ResolveError::NestedInclude, got {other:?}"),
        }
    }

    #[test]
    fn resolved_with_no_includes_is_identity_and_resolver_not_called() {
        // A config with only App entries; resolver must not be invoked.
        let root = parse("[{kernel, [{k, 1}]}, {sasl, []}].").expect("parses root");
        // `resolved_with` consumes the config, so keep a copy to compare
        // against -- that is the caller-visible cost of the explicit
        // clone the by-value signature asks for.
        let before = root.entries.clone();
        let resolved = root
            .resolved_with(|_path| -> Result<Vec<u8>, std::convert::Infallible> {
                panic!("resolver must not be called when there are no includes")
            })
            .expect("resolves");
        assert_eq!(resolved.entries.len(), 2);
        assert_eq!(resolved.entries, before);
    }
}
