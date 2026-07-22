//! `pub(crate)` helpers for decoding `erly_etf::Term` values in the
//! Elixir Dbgi metadata shape.
//!
//! Mirrors `erly-erl-ast`'s decode_helpers but adapted for the Elixir Dbgi
//! map structure (BEAM maps with atom keys, not tagged absform tuples).

use erly_etf::Term;
use erly_symbols::Atom;

use crate::error::{DbgiError, TermDescription};

// ---------------------------------------------------------------------------
// Term shape summary
// ---------------------------------------------------------------------------

/// Return a compact description of a term's top-level shape.
///
/// Used in error payloads so the caller sees something useful without having
/// the full term dumped.
pub(crate) fn describe(term: &Term) -> TermDescription {
    erly_etf::describe_term(term)
}

// ---------------------------------------------------------------------------
// Scalar extractors
// ---------------------------------------------------------------------------

/// Extract an atom from a term or return `UnexpectedShape`.
pub(crate) fn expect_atom(term: Term, context: &'static str) -> Result<Atom, DbgiError> {
    match &term {
        Term::Atom(a) => Ok(a.clone()),
        other => Err(DbgiError::UnexpectedShape {
            reason: context,
            payload: describe(other),
        }),
    }
}

/// Extract a non-negative integer as `u32` from a term.
pub(crate) fn expect_u32(term: Term, context: &'static str) -> Result<u32, DbgiError> {
    match &term {
        Term::SmallInteger(n) => Ok(u32::from(*n)),
        Term::Integer(n) if *n >= 0 => u32::try_from(*n).map_err(|_| DbgiError::UnexpectedShape {
            reason: context,
            payload: TermDescription::Integer((*n).into()),
        }),
        other => Err(DbgiError::UnexpectedShape {
            reason: context,
            payload: describe(other),
        }),
    }
}

/// Consume a proper list term and return the elements.
///
/// Accepts `Term::Nil` (empty list) or `Term::List { tail: Nil }` (proper list).
/// Rejects improper lists and non-list terms.
pub(crate) fn expect_list(mut term: Term, context: &'static str) -> Result<Vec<Term>, DbgiError> {
    match &mut term {
        Term::Nil => Ok(Vec::new()),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(DbgiError::UnexpectedShape {
                    reason: context,
                    payload: TermDescription::List {
                        length: elements.len(),
                    },
                });
            }
            Ok(std::mem::take(elements))
        }
        other => Err(DbgiError::UnexpectedShape {
            reason: context,
            payload: describe(other),
        }),
    }
}

/// Consume a BEAM map term and return the key-value pairs.
pub(crate) fn expect_map(
    mut term: Term,
    context: &'static str,
) -> Result<Vec<(Term, Term)>, DbgiError> {
    match &mut term {
        Term::Map(pairs) => Ok(std::mem::take(pairs)),
        other => Err(DbgiError::UnexpectedShape {
            reason: context,
            payload: describe(other),
        }),
    }
}

/// Look up an atom key in a map's key-value pair list.
///
/// Returns `None` if the key is absent. Returns the first matching entry.
pub(crate) fn map_get<'a>(pairs: &'a [(Term, Term)], key: &str) -> Option<&'a Term> {
    // Scan for an atom key matching `key`. Returns the first match.
    pairs.iter().find_map(|(k, v)| {
        if let Term::Atom(a) = k
            && a.as_str() == key
        {
            Some(v)
        } else {
            None
        }
    })
}

/// Look up a required atom key in a map, consuming the pair list by reference.
///
/// Returns `DbgiError::MissingKey` when absent.
pub(crate) fn map_require<'a>(
    pairs: &'a [(Term, Term)],
    key: &'static str,
) -> Result<&'a Term, DbgiError> {
    map_get(pairs, key).ok_or(DbgiError::MissingKey { key })
}

/// Consume a tuple of exact arity, returning its elements.
pub(crate) fn expect_tuple(
    mut term: Term,
    arity: usize,
    context: &'static str,
) -> Result<Vec<Term>, DbgiError> {
    match &mut term {
        Term::Tuple(elems) if elems.len() == arity => Ok(std::mem::take(elems)),
        Term::Tuple(elems) => Err(DbgiError::UnexpectedShape {
            reason: context,
            payload: TermDescription::Tuple(elems.len()),
        }),
        other => Err(DbgiError::UnexpectedShape {
            reason: context,
            payload: describe(other),
        }),
    }
}

/// Extract a line number from a clause meta property list `[{key, val}, ...]`.
///
/// Scans for the first `{:line, integer}` pair.
///
/// - Returns `Ok(None)` when no `:line` key is present (generated code may
///   omit it). Elixir uses 1-indexed lines; `None` is used for the
///   no-line-information case rather than `0`.
/// - Returns `Err(UnexpectedShape)` when the `:line` key is present but its
///   value is not a non-negative integer that fits in `u32`. A malformed
///   value is not coerced to `0`.
pub(crate) fn meta_line(meta: &[Term]) -> Result<Option<u32>, DbgiError> {
    for entry in meta {
        if let Term::Tuple(kv) = entry
            && kv.len() == 2
            && let Term::Atom(k) = &kv[0]
            && k.as_str() == "line"
        {
            match &kv[1] {
                Term::SmallInteger(n) => return Ok(Some(u32::from(*n))),
                Term::Integer(n) if *n >= 0 => {
                    return u32::try_from(*n)
                        .map(Some)
                        .map_err(|_| DbgiError::UnexpectedShape {
                            reason: "meta :line value overflow",
                            payload: TermDescription::Integer((*n).into()),
                        });
                }
                other => {
                    return Err(DbgiError::UnexpectedShape {
                        reason: "meta :line value not a non-negative integer",
                        payload: describe(other),
                    });
                }
            }
        }
    }
    Ok(None)
}

/// Extract the `:file` value from a clause meta property list.
///
/// Returns:
/// - `Ok(None)` when no `:file` key is present.
/// - `Ok(Some(path))` when present and valid UTF-8.
/// - `Err(InvalidUtf8)` when present with a binary that is not valid UTF-8.
/// - `Err(UnexpectedShape)` when present with a non-binary / non-`{binary,_}`
///   value.
pub(crate) fn meta_file(meta: &[Term]) -> Result<Option<String>, DbgiError> {
    for entry in meta {
        if let Term::Tuple(kv) = entry
            && kv.len() == 2
            && let Term::Atom(k) = &kv[0]
            && k.as_str() == "file"
        {
            // The file value can be a `{binary, line}` 2-tuple or
            // just a binary. Both shapes appear in practice.
            match &kv[1] {
                Term::Binary(bytes) => {
                    let s = String::from_utf8(bytes.clone()).map_err(|source| {
                        DbgiError::InvalidUtf8 {
                            context: "meta :file binary",
                            source,
                        }
                    })?;
                    return Ok(Some(s));
                }
                Term::Tuple(ft) if ft.len() == 2 => match &ft[0] {
                    Term::Binary(bytes) => {
                        let s = String::from_utf8(bytes.clone()).map_err(|source| {
                            DbgiError::InvalidUtf8 {
                                context: "meta :file {binary, line} first element",
                                source,
                            }
                        })?;
                        return Ok(Some(s));
                    }
                    other => {
                        return Err(DbgiError::UnexpectedShape {
                            reason: "meta :file {binary, line}: first element not a binary",
                            payload: describe(other),
                        });
                    }
                },
                other => {
                    return Err(DbgiError::UnexpectedShape {
                        reason: "meta :file value not a binary or {binary, line} tuple",
                        payload: describe(other),
                    });
                }
            }
        }
    }
    Ok(None)
}
