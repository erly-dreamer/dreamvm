//! `pub(crate)` helpers for decoding `erly_etf::Term` values in the
//! Elixir Dbgi metadata shape.
//!
//! Mirrors `erly_syntax::erl_ast`'s decode_helpers but adapted for the Elixir Dbgi
//! map structure (BEAM maps with atom keys, not tagged absform tuples).

use erly_etf::Term;
use erly_symbols::Atom;

use crate::elixir_dbgi::error::{DbgiError, TermDescription};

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

/// Non-negative integer value of a term, if it fits `u32`.
///
/// Accepts all three integer wire carriers (`SmallInteger`, `Integer`,
/// `BigInt`): [`erly_etf::term_to_u64`] reads the logical value and this
/// helper narrows it to the `u32` domain. `None` for any other term
/// shape, a negative value, or a magnitude above `u32::MAX`.
fn term_to_u32(term: &Term) -> Option<u32> {
    erly_etf::term_to_u64(term).and_then(|value| u32::try_from(value).ok())
}

/// Extract a non-negative integer that fits `u32` from a term.
///
/// All three integer wire carriers are accepted (see [`term_to_u32`]):
/// any other shape, a negative value, or a magnitude above `u32::MAX`
/// surfaces `UnexpectedShape` carrying `describe(term)`.
pub(crate) fn expect_u32(term: &Term, context: &'static str) -> Result<u32, DbgiError> {
    term_to_u32(term).ok_or_else(|| DbgiError::UnexpectedShape {
        reason: context,
        payload: describe(term),
    })
}

/// Validate borrowed binary bytes and copy them into an owned UTF-8 string.
pub(crate) fn utf8_string(bytes: &[u8], context: &'static str) -> Result<String, DbgiError> {
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|source| DbgiError::InvalidUtf8 { context, source })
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
///
/// Keys must be unique under the ETF decoder's exact key order
/// ([`erly_etf::compare_terms_exact`], the comparison behind its
/// `MAP_EXT` duplicate-key admission): that order reads
/// `SmallInteger(1)` and `Integer(1)` as the same key even though
/// derived `Term` equality distinguishes the wire carriers. A
/// caller-owned `Term` handed straight to
/// [`crate::elixir_dbgi::parse_module`] bypasses the decoder, so the
/// admission boundary re-checks it here. A duplicate key surfaces as
/// `UnexpectedShape` naming the duplicated key rather than silently
/// letting first-match-wins reads hide the second entry.
pub(crate) fn expect_map(
    mut term: Term,
    context: &'static str,
) -> Result<Vec<(Term, Term)>, DbgiError> {
    match &mut term {
        Term::Map(pairs) => {
            let pairs = std::mem::take(pairs);
            // Sorted duplicate check in ETF exact key order: sorting the
            // keys by the total order puts equal keys adjacent, so one
            // adjacent pass finds every duplicate. The returned pairs
            // keep their input order; only the check sees the sorted
            // copy.
            let mut keys: Vec<&Term> = pairs.iter().map(|(key, _)| key).collect();
            keys.sort_by(|a, b| erly_etf::compare_terms_exact(a, b));
            for window in keys.windows(2) {
                if erly_etf::compare_terms_exact(window[0], window[1]).is_eq() {
                    return Err(DbgiError::UnexpectedShape {
                        reason: "duplicate map key",
                        payload: describe(window[1]),
                    });
                }
            }
            Ok(pairs)
        }
        other => Err(DbgiError::UnexpectedShape {
            reason: context,
            payload: describe(other),
        }),
    }
}

/// Remove and return an atom-keyed value from an owned map pair list.
///
/// Returns `None` if the key is absent. Returns the first matching entry.
pub(crate) fn map_take(pairs: &mut Vec<(Term, Term)>, key: &str) -> Option<Term> {
    let index = pairs
        .iter()
        .position(|(candidate, _)| matches!(candidate, Term::Atom(a) if a.as_str() == key))?;
    Some(pairs.swap_remove(index).1)
}

/// Remove and return a required atom-keyed value from an owned map pair list.
///
/// Returns `DbgiError::MissingKey` when absent.
pub(crate) fn map_take_required(
    pairs: &mut Vec<(Term, Term)>,
    key: &'static str,
) -> Result<Term, DbgiError> {
    map_take(pairs, key).ok_or(DbgiError::MissingKey { key })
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

/// Extract a line number from a metadata keyword list `[{key, val}, ...]`.
///
/// Scans for the first `{:line, integer}` pair.
///
/// - Returns `Ok(None)` when no `:line` key is present (generated code may
///   omit it). Elixir uses 1-indexed lines; `None` is used for the
///   no-line-information case rather than `0`.
/// - Returns `Err(UnexpectedShape)` when the `:line` key is present but its
///   value is not a non-negative integer that fits in `u32` (across all
///   three integer wire carriers, see [`expect_u32`]). A malformed value
///   is not coerced to `0`.
pub(crate) fn meta_line(meta: &[Term]) -> Result<Option<u32>, DbgiError> {
    for entry in meta {
        if let Term::Tuple(kv) = entry
            && kv.len() == 2
            && let Term::Atom(k) = &kv[0]
            && k.as_str() == "line"
        {
            return expect_u32(
                &kv[1],
                "meta :line value not a non-negative integer that fits u32",
            )
            .map(Some);
        }
    }
    Ok(None)
}

/// Extract the `:file` value from a metadata keyword list.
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
                    let s = utf8_string(bytes, "meta :file binary")?;
                    return Ok(Some(s));
                }
                Term::Tuple(ft) if ft.len() == 2 => match &ft[0] {
                    Term::Binary(bytes) => {
                        let s = utf8_string(bytes, "meta :file {binary, line} first element")?;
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
