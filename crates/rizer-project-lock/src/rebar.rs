//! rebar.lock parser.
//!
//! rebar.lock is an Erlang term file consumed by `file:consult/1`. It
//! contains one or two top-level terms:
//!
//! - First (always present): `{Vsn :: string(), [DepEntry]}`
//!   where each `DepEntry` is `{Name :: binary, Source :: tuple, Level :: integer}`.
//! - Second (optional, not yet parsed at v0.1): hash tuples
//!   `[{pkg_hash, [...]}, {pkg_hash_ext, [...]}]`.
//!
//! Source variants the first-term parser recognises:
//! - `{pkg, Name :: binary, Vsn :: binary}` -- hex.pm package
//! - `{git, Url :: binary, Ref :: binary}` -- git at a ref
//! - `{git_subdir, Url :: binary, Ref :: binary, SubDir :: binary}` -- git in a subdirectory
//!
//! Any other source tag surfaces as `PackageSource::Unrecognised`.
//!
//! v0.1 defers the second-term `pkg_hash` / `pkg_hash_ext` parsing (see scope
//! doc Deferred section), so `checksum_outer` and `checksum_inner` are always
//! `None` for rebar3 input.

use rizer_erl_term::parse_terms;
use rizer_etf::Term;

use crate::error::LockfileError;
use crate::types::{LockedPackage, Lockfile, PackageSource};

/// Parse raw `rebar.lock` bytes into a typed [`Lockfile`].
///
/// The input must be a `file:consult/1`-shaped byte sequence. An optional
/// second top-level term (the `pkg_hash` / `pkg_hash_ext` list) is silently
/// ignored at v0.1; `checksum_outer` and `checksum_inner` are `None` for all
/// returned packages.
///
/// Returns `Ok(Lockfile { packages: vec![], .. })` for the degenerate `[].`
/// empty-list variant that rebar3 writes when there are no dependencies.
pub fn parse_rebar_lock(bytes: &[u8]) -> Result<Lockfile, LockfileError> {
    // rebar.lock is consumed by file:consult/1 -- parse as a sequence of terms.
    let terms = parse_terms(bytes).map_err(|e| LockfileError::Parse {
        detail: e.to_string(),
    })?;

    if terms.is_empty() {
        // Completely empty file -- treat as empty lockfile with no version.
        return Ok(Lockfile {
            format_version: None,
            packages: vec![],
        });
    }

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
            packages.push(parse_dep_entry(dep)?);
        }
        return Ok(Lockfile {
            format_version: None,
            packages,
        });
    }

    // Otherwise expect the canonical 2-tuple `{Vsn, [Deps]}`.
    let top = as_tuple(first).ok_or_else(|| LockfileError::NotLockfileTuple {
        got: rizer_etf::describe_term(first),
    })?;

    if top.len() != 2 {
        return Err(LockfileError::NotLockfileTuple {
            got: rizer_etf::describe_term(first),
        });
    }

    // First element: version string (binary or charlist).
    let format_version = parse_string(&top[0]).ok_or_else(|| LockfileError::NotLockfileTuple {
        got: rizer_etf::describe_term(first),
    })?;

    // Second element: dep list.
    let dep_list = as_proper_list(&top[1]).ok_or_else(|| LockfileError::NotLockfileTuple {
        got: rizer_etf::describe_term(first),
    })?;

    let mut packages = Vec::with_capacity(dep_list.len());
    for dep in dep_list {
        packages.push(parse_dep_entry(dep)?);
    }

    Ok(Lockfile {
        format_version: Some(format_version),
        packages,
    })
}

// ---------------------------------------------------------------------------
// Dep-entry decoder
// ---------------------------------------------------------------------------

fn parse_dep_entry(dep: &Term) -> Result<LockedPackage, LockfileError> {
    let tuple = as_tuple(dep).ok_or_else(|| LockfileError::BadDepEntry {
        detail: format!(
            "dep entry is not a tuple; got {}",
            rizer_etf::describe_term(dep)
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
            rizer_etf::describe_term(&tuple[0])
        ),
    })?;

    let source = parse_source(&name, &tuple[1])?;

    let level = parse_level(&tuple[2]).ok_or_else(|| LockfileError::BadDepEntry {
        detail: format!(
            "dep level is not a non-negative integer for {name:?}; got {}",
            rizer_etf::describe_term(&tuple[2])
        ),
    })?;

    Ok(LockedPackage {
        name,
        source,
        level: Some(level),
        checksum_outer: None,
        checksum_inner: None,
    })
}

fn parse_source(dep_name: &str, term: &Term) -> Result<PackageSource, LockfileError> {
    let tuple = as_tuple(term).ok_or_else(|| LockfileError::BadDepEntry {
        detail: format!(
            "source for {dep_name:?} is not a tuple; got {}",
            rizer_etf::describe_term(term)
        ),
    })?;

    if tuple.is_empty() {
        return Err(LockfileError::BadDepEntry {
            detail: format!("source for {dep_name:?} is an empty tuple"),
        });
    }

    let tag = match &tuple[0] {
        Term::Atom(a) => a.as_str().to_owned(),
        other => {
            return Err(LockfileError::BadDepEntry {
                detail: format!(
                    "source tag for {dep_name:?} is not an atom; got {}",
                    rizer_etf::describe_term(other)
                ),
            });
        }
    };

    match tag.as_str() {
        "pkg" => parse_pkg_source(dep_name, tuple),
        "git" => parse_git_source(dep_name, tuple, false),
        "git_subdir" => parse_git_source(dep_name, tuple, true),
        _ => {
            // Unknown source kind -- surface as Unrecognised.
            let payload = format_tuple_tail(&tuple[1..]);
            Ok(PackageSource::Unrecognised { tag, payload })
        }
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
            rizer_etf::describe_term(&tuple[1])
        ),
    })?;

    let version = parse_string(&tuple[2]).ok_or_else(|| LockfileError::BadDepEntry {
        detail: format!(
            "pkg source for {dep_name:?}: version is not a binary; got {}",
            rizer_etf::describe_term(&tuple[2])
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
            rizer_etf::describe_term(&tuple[1])
        ),
    })?;

    let reference = parse_git_ref(&tuple[2]).ok_or_else(|| LockfileError::BadDepEntry {
        detail: format!(
            "git source for {dep_name:?}: ref is not a binary or {{ref|tag|branch, _}} \
             tuple; got {}",
            rizer_etf::describe_term(&tuple[2])
        ),
    })?;

    let sub_dir = if with_subdir {
        let sd = parse_string(&tuple[3]).ok_or_else(|| LockfileError::BadDepEntry {
            detail: format!(
                "git_subdir source for {dep_name:?}: subdir is not a binary; got {}",
                rizer_etf::describe_term(&tuple[3])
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

fn as_proper_list(term: &Term) -> Option<Vec<&Term>> {
    match term {
        Term::Nil => Some(Vec::new()),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return None;
            }
            Some(elements.iter().collect())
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
/// Per `rebar_git_resource.erl` (and `rebar_git_subdir_resource.erl`),
/// rebar3 always lock-resolves git deps to `{ref, Sha}` regardless of
/// whether the user wrote `{branch, _}`, `{tag, _}`, or just a SHA. We
/// accept the resolved tuple form (`{ref|tag|branch, Inner}`) and the
/// bare-binary form for completeness, returning the inner string in both
/// cases. The wrapper tag is dropped because the locked artefact is
/// always a fixed commit; preserving the tag would mislead consumers
/// about whether re-resolution is needed.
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
