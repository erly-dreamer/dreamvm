//! `sys.config` / `app.config` parser and typed model.

use std::collections::BTreeMap;

use rizer_etf::Term;
use rizer_symbols::Atom;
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
    /// A string-literal include directive. v0.1 surfaces the raw path;
    /// resolving it is a consumer concern (sans-io).
    Include {
        /// The include path, decoded from the originating Erlang
        /// string (list-of-integers) into Rust UTF-8. List elements
        /// outside the valid Unicode scalar value range (surrogates in
        /// `0xD800..=0xDFFF`, values above `0x10FFFF`) cause
        /// [`SysConfigError::InvalidIncludeCodepoint`] with the
        /// offending value.
        path: String,
    },
}

/// `sys.config` parse / validation error.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SysConfigError {
    /// The underlying Erlang term parse failed.
    #[error("parse error: {0}")]
    Parse(#[from] rizer_erl_term::ParseError),
    /// The file contained zero terms. OTP's reader takes the first
    /// term as the config; an empty file is a structural error.
    #[error("sys.config file is empty (no terms)")]
    Empty,
    /// The file contained more than one term. OTP's
    /// `application_controller:scan_file/1` asserts that input
    /// after the first term is whitespace-only, returning
    /// `config_error()` if not. This parser matches that contract.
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
    /// A list element was neither a 2-tuple nor a proper string
    /// include path.
    #[error("invalid entry: must be a 2-tuple or include string")]
    InvalidEntry {
        /// The offending term, preserved for diagnostics.
        term: Term,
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
    /// (UTF-16 surrogate in `0xD800..=0xDFFF`, or a value above `0x10FFFF`).
    #[error("include path contains invalid Unicode codepoint: 0x{value:04X}")]
    InvalidIncludeCodepoint {
        /// The offending codepoint value.
        value: u32,
    },
}

impl SysConfig {
    /// Apply OTP's last-wins merge across all `App` entries.
    ///
    /// Includes are skipped (resolving them requires I/O). Within a
    /// single `App` entry's env, duplicate keys are **last-wins**
    /// (`BTreeMap::insert` semantics); note that this diverges from
    /// OTP's `proplists:get_value` first-wins behaviour, documented
    /// in the crate scope doc's Open Questions (#1). Across `App`
    /// entries with the same name, later entries overwrite earlier
    /// ones per `application_controller:merge_env/2` (which we DO
    /// match).
    ///
    /// The returned `BTreeMap` orders applications alphabetically
    /// by `AppName` (and per-app keys alphabetically as well) --
    /// source order is preserved by `SysConfig::entries`, but the
    /// merged view sorts. Consumers that need source order should
    /// fold over `self.entries` directly.
    pub fn merged_env(&self) -> BTreeMap<Atom, BTreeMap<Atom, Term>> {
        let mut out: BTreeMap<Atom, BTreeMap<Atom, Term>> = BTreeMap::new();
        for entry in &self.entries {
            if let SysConfigEntry::App { name, env } = entry {
                let bucket = out.entry(name.clone()).or_default();
                for (k, v) in env {
                    bucket.insert(k.clone(), v.clone());
                }
            }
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

/// Parse a `sys.config` / `app.config` file into a typed [`SysConfig`].
///
/// Total over the input shape; never panics. Errors are recoverable
/// (typed [`SysConfigError`]).
///
/// OTP's `application_controller:scan_file/1` asserts that input after
/// the first term is whitespace-only, returning `config_error()` if
/// not. This parser matches that contract: exactly one term is required
/// and [`SysConfigError::TrailingTerm`] is returned when the file
/// contains more.
pub fn parse_sys_config(bytes: &[u8]) -> Result<SysConfig, SysConfigError> {
    let terms = rizer_erl_term::parse_terms(bytes)?;
    let count = terms.len();
    if count > 1 {
        return Err(SysConfigError::TrailingTerm { count });
    }
    let first = terms.into_iter().next().ok_or(SysConfigError::Empty)?;
    let elements = match first {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements,
        other => {
            return Err(SysConfigError::NotAList {
                kind: term_kind(&other),
            });
        }
    };
    let mut entries: Vec<SysConfigEntry> = Vec::with_capacity(elements.len());
    for term in elements {
        entries.push(parse_entry(term)?);
    }
    Ok(SysConfig { entries })
}

fn parse_entry(term: Term) -> Result<SysConfigEntry, SysConfigError> {
    // 2-tuple shape: `{AppName, EnvList}`.
    if let Term::Tuple(elems) = &term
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
        let env = parse_env_list(&elems[1])?;
        return Ok(SysConfigEntry::App { name, env });
    }
    // String / list shape: include directive.
    match string_to_utf8(&term) {
        Ok(Some(path)) => return Ok(SysConfigEntry::Include { path }),
        Ok(None) => {}
        Err(value) => return Err(SysConfigError::InvalidIncludeCodepoint { value }),
    }
    Err(SysConfigError::InvalidEntry { term })
}

fn parse_env_list(term: &Term) -> Result<Vec<(Atom, Term)>, SysConfigError> {
    let elements = list_elements(term).ok_or(SysConfigError::EnvNotProplist)?;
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
        env.push((key, pair[1].clone()));
    }
    Ok(env)
}

/// If `term` is a proper list, return its elements. Otherwise `None`.
fn list_elements(term: &Term) -> Option<&[Term]> {
    match term {
        Term::Nil => Some(&[]),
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
/// - `Err(codepoint)` if an element is an integer but is not a valid
///   Unicode scalar value (UTF-16 surrogate in `0xD800..=0xDFFF`, or a
///   value above `0x10FFFF`). The caller maps this to a typed error that
///   carries the offending value.
///
/// `Nil` and the empty proper list `[]` decode to an empty string.
/// OTP's `check_conf_sys/4` matches `is_list(File)` -- so an empty
/// list passes the include-branch guard and OTP attempts to load it,
/// failing at `erl_prim_loader:read_file_info`. v0.1 mirrors that
/// shape: an empty path surfaces as `Include { path: "" }` and the
/// consumer encounters the failure at resolution time.
fn string_to_utf8(term: &Term) -> Result<Option<String>, u32> {
    let Some(elements) = list_elements(term) else {
        return Ok(None);
    };
    if elements.is_empty() {
        return Ok(Some(String::new()));
    }
    let mut out = String::with_capacity(elements.len());
    for elem in elements {
        let codepoint = match elem {
            Term::SmallInteger(b) => u32::from(*b),
            Term::Integer(i) if *i >= 0 => match u32::try_from(*i) {
                Ok(v) => v,
                Err(_) => return Ok(None),
            },
            _ => return Ok(None),
        };
        match char::from_u32(codepoint) {
            Some(ch) => out.push(ch),
            None => return Err(codepoint),
        }
    }
    Ok(Some(out))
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
        Term::Pid(_) => "pid",
        Term::Port(_) => "port",
        Term::Reference(_) => "reference",
        Term::Export(_) => "export",
        Term::NewFun(_) => "fun",
        // Distribution-layer artifact: rizer_etf::decode rejects tag 82 with
        // UnknownTag, so this variant cannot appear in terms read from disk.
        Term::AtomCacheRef(_) => {
            unreachable!("Term::AtomCacheRef in sys.config ETF")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> Result<SysConfig, SysConfigError> {
        parse_sys_config(src.as_bytes())
    }

    #[test]
    fn empty_list_yields_no_entries() {
        let cfg = parse("[].").expect("parses");
        assert!(cfg.entries.is_empty());
        assert!(cfg.merged_env().is_empty());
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
    fn within_app_duplicate_keys_are_last_wins() {
        // merged_env uses BTreeMap::insert, so duplicate keys within a
        // single App env are last-wins. This diverges from OTP's
        // proplists:get_value first-wins semantics; see the crate scope
        // doc's Open Questions (#1).
        let cfg = parse("[{a, [{k, 1}, {k, 2}]}].").expect("parses");
        let env = cfg.merged_env();
        let a: Atom = "a".parse().unwrap();
        let k: Atom = "k".parse().unwrap();
        assert_eq!(env.get(&a).unwrap().get(&k), Some(&Term::SmallInteger(2)));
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
        // 0xD800 (55296) is a UTF-16 surrogate -- not a valid Unicode
        // scalar value. OTP would write this as a list-of-integers;
        // we must surface a typed error rather than falling through to
        // InvalidEntry.
        let err = parse("[{kernel, []}, [55296]].").unwrap_err();
        assert!(
            matches!(
                err,
                SysConfigError::InvalidIncludeCodepoint { value: 55296 }
            ),
            "expected InvalidIncludeCodepoint {{ value: 55296 }}, got {err:?}"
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
        // doc). Use a literal `<<"hello">>` -- the rizer-erl-term parser
        // accepts this shape and the validator forwards the Term verbatim.
        let cfg = parse("[{kernel, [{greeting, <<\"hello\">>}]}].").expect("parses");
        assert_eq!(cfg.entries.len(), 1);
        let merged = cfg.merged_env();
        let kernel: Atom = "kernel".parse().unwrap();
        let greeting: Atom = "greeting".parse().unwrap();
        let val = merged.get(&kernel).and_then(|env| env.get(&greeting));
        // The value must be a Term::Binary carrying the original bytes.
        match val {
            Some(rizer_etf::Term::Binary(bytes)) => {
                assert_eq!(bytes.as_slice(), b"hello");
            }
            other => panic!("expected Term::Binary(b\"hello\"), got {other:?}"),
        }
    }
}
