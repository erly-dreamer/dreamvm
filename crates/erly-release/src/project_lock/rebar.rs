//! rebar.lock parser.
//!
//! rebar.lock is an Erlang term file consumed by `file:consult/1`. It
//! contains one or two top-level terms:
//!
//! - First (always present): `{Vsn :: string(), [DepEntry]}`
//!   where each `DepEntry` is `{Name :: binary, Source :: tuple, Level :: integer}`.
//! - Second (optional): hash tuples
//!   `[{pkg_hash, [{Name, Hash}]}, {pkg_hash_ext, [{Name, HashExt}]}]`.
//!   When present and well-formed, `checksum_inner` and `checksum_outer` are
//!   populated from `pkg_hash` and `pkg_hash_ext` respectively. Absent or
//!   malformed second terms leave checksums as `None` (best-effort enrichment).
//!
//! Source variants the first-term parser recognises:
//! - `{pkg, Name :: binary, Vsn :: binary}` -- hex.pm package
//! - `{git, Url :: binary, Ref :: binary}` -- git at a ref
//! - `{git_subdir, Url :: binary, Ref :: binary, SubDir :: binary}` -- git in a subdirectory
//!
//! Any other source tag surfaces as `PackageSource::Unrecognised`.

use std::collections::HashMap;

use erly_etf::Term;
use erly_etf::consult::parse_terms;

use super::error::LockfileError;
use super::types::{LockedPackage, Lockfile, PackageSource};

/// Parse raw `rebar.lock` bytes into a typed [`Lockfile`].
///
/// The input must be a `file:consult/1`-shaped byte sequence. When an optional
/// second top-level term (the `pkg_hash` / `pkg_hash_ext` list) is present and
/// well-formed, `checksum_inner` and `checksum_outer` are populated from it.
/// An absent or malformed second term leaves checksums as `None` (best-effort
/// enrichment, never fails the parse).
///
/// Returns `Ok(Lockfile { packages: vec![], .. })` for the degenerate `[].`
/// empty-list variant that rebar3 writes when there are no dependencies.
pub fn parse_rebar_lock(bytes: &[u8]) -> Result<Lockfile, LockfileError> {
    // rebar.lock is consumed by file:consult/1 -- parse as a sequence of terms.
    let terms = parse_terms(bytes).map_err(|source| LockfileError::RebarParse { source })?;

    if terms.is_empty() {
        // Completely empty file -- treat as empty lockfile with no version.
        return Ok(Lockfile {
            format_version: None,
            packages: vec![],
        });
    }

    // Second term (optional): `[{pkg_hash, [...]}, {pkg_hash_ext, [...]}]`.
    // Parse it first so hash lookup is available when building LockedPackage
    // entries. Silently discard any shape we don't recognise.
    let mut hash_map: HashMap<String, HashPair> =
        terms.get(1).and_then(parse_hash_term).unwrap_or_default();

    // First term: one of three shapes rebar3 writes.
    //
    // - `{Vsn, [DepEntry]}` -- canonical versioned format (hex-only or
    //   mixed projects with hash attrs).
    // - `[DepEntry, ...]` -- "beta" bare-list format (git-only, path-only,
    //   or any non-hexpm-only project where hash attrs do not apply). Per
    //   `rebar_config:write_lock_file/2` (`io_lib:format("~p.~n", [NewLocks])`),
    //   the lock file is whatever shape `NewLocks` happens to be.
    // - `[]` -- the degenerate empty case (no deps).
    let first = &terms[0];

    // Bare-list forms (both the empty and non-empty cases): no version
    // header is present.
    if let Some(dep_list) = as_proper_list(first) {
        let mut packages = Vec::with_capacity(dep_list.len());
        for dep in dep_list {
            packages.push(parse_dep_entry(dep, &mut hash_map)?);
        }
        return Ok(Lockfile {
            format_version: None,
            packages,
        });
    }

    // Otherwise expect the canonical 2-tuple `{Vsn, [Deps]}`.
    let top = as_tuple(first).ok_or_else(|| LockfileError::NotLockfileTuple {
        got: erly_etf::describe_term(first),
    })?;

    if top.len() != 2 {
        return Err(LockfileError::NotLockfileTuple {
            got: erly_etf::describe_term(first),
        });
    }

    // First element: version string (binary or charlist).
    let format_version = parse_string(&top[0]).ok_or_else(|| LockfileError::NotLockfileTuple {
        got: erly_etf::describe_term(first),
    })?;

    // Second element: dep list.
    let dep_list = as_proper_list(&top[1]).ok_or_else(|| LockfileError::NotLockfileTuple {
        got: erly_etf::describe_term(first),
    })?;

    let mut packages = Vec::with_capacity(dep_list.len());
    for dep in dep_list {
        packages.push(parse_dep_entry(dep, &mut hash_map)?);
    }

    Ok(Lockfile {
        format_version: Some(format_version),
        packages,
    })
}

// ---------------------------------------------------------------------------
// Second-term hash parser
// ---------------------------------------------------------------------------

/// Per-package checksum pair: (outer / archive hash, inner / contents hash).
type HashPair = (Option<String>, Option<String>);

/// Parse the optional second top-level term of a rebar.lock file.
///
/// The expected shape is:
/// ```erlang
/// [{pkg_hash,    [{<<"name">>, <<"HEX">>}, ...]},
///  {pkg_hash_ext,[{<<"name">>, <<"HEX">>}, ...]}]
/// ```
///
/// Returns a map of package name -> (outer_hash, inner_hash), where the
/// `pkg_hash` proplist supplies the INNER hash and `pkg_hash_ext` the OUTER
/// one. Any element
/// that does not match the expected shape is silently skipped; the function
/// itself returns `None` only when the top-level shape is not a proper list.
fn parse_hash_term(term: &Term) -> Option<HashMap<String, HashPair>> {
    let entries = as_proper_list(term)?;

    // Collect pkg_hash and pkg_hash_ext proplists from the top-level list.
    let mut outer: Option<&[Term]> = None;
    let mut inner: Option<&[Term]> = None;

    for entry in entries {
        let tuple = match as_tuple(entry) {
            Some(t) if t.len() == 2 => t,
            _ => continue,
        };
        let key = match &tuple[0] {
            Term::Atom(a) => a.as_str(),
            _ => continue,
        };
        match key {
            // rebar3's internal lock tuple is
            // `{pkg, Name, Vsn, OldHash, Hash}` and `split_locks/4` routes
            // `OldHash` to `pkg_hash`, `Hash` to `pkg_hash_ext`
            // (`rebar_config.erl`). `update_source/3` then binds those to
            // `inner_checksum` / `outer_checksum` respectively
            // (`rebar_app_utils.erl`). So `pkg_hash` is the INNER hash.
            "pkg_hash" => {
                inner = as_proper_list(&tuple[1]);
            }
            "pkg_hash_ext" => {
                outer = as_proper_list(&tuple[1]);
            }
            _ => {}
        }
    }

    // Fold both proplists straight into the result map: each name is hashed
    // once, into the map that is actually returned.
    let mut result: HashMap<String, HashPair> = HashMap::new();
    absorb_hashes(outer, &mut result, |pair| &mut pair.0);
    absorb_hashes(inner, &mut result, |pair| &mut pair.1);

    Some(result)
}

/// Fold one `{Name, Hash}` proplist into `result`, writing each hash through
/// `slot`.
///
/// Elements that are not `{Name, Hash}` 2-tuples of decodable strings are
/// skipped -- the second top-level term is best-effort enrichment and never
/// fails the parse.
fn absorb_hashes(
    pairs: Option<&[Term]>,
    result: &mut HashMap<String, HashPair>,
    slot: impl Fn(&mut HashPair) -> &mut Option<String>,
) {
    for pair in pairs.unwrap_or_default() {
        let t = match as_tuple(pair) {
            Some(t) if t.len() == 2 => t,
            _ => continue,
        };
        let (Some(name), Some(hash)) = (parse_string(&t[0]), parse_string(&t[1])) else {
            continue;
        };
        *slot(result.entry(name).or_default()) = Some(hash);
    }
}

// ---------------------------------------------------------------------------
// Dep-entry decoder
// ---------------------------------------------------------------------------

fn parse_dep_entry(
    dep: &Term,
    hashes: &mut HashMap<String, HashPair>,
) -> Result<LockedPackage, LockfileError> {
    let tuple = as_tuple(dep).ok_or_else(|| LockfileError::BadDepEntry {
        detail: format!(
            "dep entry is not a tuple; got {}",
            erly_etf::describe_term(dep)
        ),
    })?;

    if tuple.len() != 3 {
        return Err(LockfileError::BadDepEntry {
            detail: format!(
                "dep entry is not a 3-tuple {{Name, Source, Level}}; got {}-tuple",
                tuple.len()
            ),
        });
    }

    let name = parse_string(&tuple[0]).ok_or_else(|| LockfileError::BadDepEntry {
        detail: format!(
            "dep name is not a binary or string; got {}",
            erly_etf::describe_term(&tuple[0])
        ),
    })?;

    let source = parse_source(&name, &tuple[1])?;

    let level = parse_level(&tuple[2]).ok_or_else(|| LockfileError::BadDepEntry {
        detail: format!(
            "dep level is not a non-negative integer for {name:?}; got {}",
            erly_etf::describe_term(&tuple[2])
        ),
    })?;

    // The hash proplists key on the dep name, so an entry belongs to exactly
    // one package: take it rather than cloning both checksum strings.
    let (checksum_outer, checksum_inner) = hashes.remove(&name).unwrap_or_default();

    Ok(LockedPackage {
        name,
        source,
        level: Some(level),
        checksum_outer,
        checksum_inner,
    })
}

fn parse_source(dep_name: &str, term: &Term) -> Result<PackageSource, LockfileError> {
    let tuple = as_tuple(term).ok_or_else(|| LockfileError::BadDepEntry {
        detail: format!(
            "source for {dep_name:?} is not a tuple; got {}",
            erly_etf::describe_term(term)
        ),
    })?;

    if tuple.is_empty() {
        return Err(LockfileError::BadDepEntry {
            detail: format!("source for {dep_name:?} is an empty tuple"),
        });
    }

    let Term::Atom(tag) = &tuple[0] else {
        return Err(LockfileError::BadDepEntry {
            detail: format!(
                "source tag for {dep_name:?} is not an atom; got {}",
                erly_etf::describe_term(&tuple[0])
            ),
        });
    };

    match tag.as_str() {
        "pkg" => parse_pkg_source(dep_name, tuple),
        "git" => parse_git_source(dep_name, tuple, false),
        "git_subdir" => parse_git_source(dep_name, tuple, true),
        // Unknown source kind -- surface as Unrecognised. Only this arm needs
        // the tag as an owned String.
        other => Ok(PackageSource::Unrecognised {
            tag: other.to_owned(),
            payload: format_tuple_tail(&tuple[1..]),
        }),
    }
}

fn parse_pkg_source(dep_name: &str, tuple: &[Term]) -> Result<PackageSource, LockfileError> {
    // `{pkg, Name :: binary, Vsn :: binary}`
    if tuple.len() != 3 {
        return Err(LockfileError::BadDepEntry {
            detail: format!(
                "pkg source for {dep_name:?} has wrong arity: expected 3-tuple, got {}",
                tuple.len()
            ),
        });
    }

    let package = parse_string(&tuple[1]).ok_or_else(|| LockfileError::BadDepEntry {
        detail: format!(
            "pkg source for {dep_name:?}: package name is not a binary; got {}",
            erly_etf::describe_term(&tuple[1])
        ),
    })?;

    let version = parse_string(&tuple[2]).ok_or_else(|| LockfileError::BadDepEntry {
        detail: format!(
            "pkg source for {dep_name:?}: version is not a binary; got {}",
            erly_etf::describe_term(&tuple[2])
        ),
    })?;

    Ok(PackageSource::Hex {
        package,
        version,
        build_tools: vec![],
        repo: None,
    })
}

fn parse_git_source(
    dep_name: &str,
    tuple: &[Term],
    with_subdir: bool,
) -> Result<PackageSource, LockfileError> {
    // `{git, Url, Ref}` or `{git_subdir, Url, Ref, SubDir}`
    let expected_len = if with_subdir { 4 } else { 3 };
    if tuple.len() != expected_len {
        return Err(LockfileError::BadDepEntry {
            detail: format!(
                "{} source for {dep_name:?} has wrong arity: expected {expected_len}-tuple, got {}",
                if with_subdir { "git_subdir" } else { "git" },
                tuple.len()
            ),
        });
    }

    let url = parse_string(&tuple[1]).ok_or_else(|| LockfileError::BadDepEntry {
        detail: format!(
            "git source for {dep_name:?}: url is not a binary; got {}",
            erly_etf::describe_term(&tuple[1])
        ),
    })?;

    let reference = parse_git_ref(&tuple[2]).ok_or_else(|| LockfileError::BadDepEntry {
        detail: format!(
            "git source for {dep_name:?}: ref is not a binary or {{ref|tag|branch, _}} \
             tuple; got {}",
            erly_etf::describe_term(&tuple[2])
        ),
    })?;

    let sub_dir = if with_subdir {
        let sd = parse_string(&tuple[3]).ok_or_else(|| LockfileError::BadDepEntry {
            detail: format!(
                "git_subdir source for {dep_name:?}: subdir is not a binary; got {}",
                erly_etf::describe_term(&tuple[3])
            ),
        })?;
        Some(sd)
    } else {
        None
    };

    Ok(PackageSource::Git {
        url,
        reference,
        sub_dir,
    })
}

// ---------------------------------------------------------------------------
// Low-level helpers
// ---------------------------------------------------------------------------

fn as_tuple(term: &Term) -> Option<&[Term]> {
    match term {
        Term::Tuple(elems) => Some(elems.as_slice()),
        _ => None,
    }
}

fn as_proper_list(term: &Term) -> Option<&[Term]> {
    match term {
        Term::Nil => Some(&[]),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            Some(elements.as_slice())
        }
        _ => None,
    }
}

/// Decode a binary or charlist term into a `String`.
///
/// rebar.lock writes package names and version strings as binaries
/// (`<<"name">>`). Charlists are accepted too for completeness.
fn parse_string(term: &Term) -> Option<String> {
    match term {
        Term::Binary(bytes) => std::str::from_utf8(bytes).ok().map(str::to_owned),
        Term::Nil => Some(String::new()),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return None;
            }
            elements
                .iter()
                .map(|e| match e {
                    Term::SmallInteger(b) => char::from_u32(u32::from(*b)),
                    Term::Integer(i) if *i >= 0 => char::from_u32(*i as u32),
                    _ => None,
                })
                .collect()
        }
        _ => None,
    }
}

/// Decode a git ref slot.
///
/// Two accepted shapes:
/// - **Bare string** (binary). The locked SHA written without a wrapper,
///   which `rebar_git_resource.erl` produces in some lock-version paths
///   and which appears in real lockfiles in the wild.
/// - **Wrapper tuple** `{ref|tag|branch, Inner}`. After lock-resolution
///   (see `rebar_git_resource.erl` / `rebar_git_subdir_resource.erl`)
///   the inner value is always a fixed commit SHA; the wrapper tag is
///   dropped because preserving it would mislead callers about
///   whether re-resolution is needed.
fn parse_git_ref(term: &Term) -> Option<String> {
    if let Some(s) = parse_string(term) {
        return Some(s);
    }
    let tuple = as_tuple(term)?;
    if tuple.len() != 2 {
        return None;
    }
    match &tuple[0] {
        Term::Atom(a) if matches!(a.as_str(), "ref" | "tag" | "branch") => parse_string(&tuple[1]),
        _ => None,
    }
}

fn parse_level(term: &Term) -> Option<u32> {
    match term {
        Term::SmallInteger(n) => Some(u32::from(*n)),
        Term::Integer(n) if *n >= 0 => Some(*n as u32),
        _ => None,
    }
}

/// Format the tail of a source tuple (everything after the tag) as a raw
/// string for use in `Unrecognised { payload }`.
fn format_tuple_tail(tail: &[Term]) -> String {
    tail.iter()
        .map(|t| format!("{t:?}"))
        .collect::<Vec<_>>()
        .join(", ")
}
