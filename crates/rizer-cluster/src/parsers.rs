//! Low-level ETF `Term` destructuring helpers shared across submodules.
//!
//! Every function here takes a `&Term` reference and either extracts the
//! requested inner value or returns `ReplyParseError`. Functions are
//! intentionally small and single-purpose so submodule parsers stay readable.

use rizer_etf::Term;
use rizer_symbols::{Atom, Pid};

use crate::error::{ReplyParseError, TermDescription, describe_term};

// ---------------------------------------------------------------------------
// Primitive extractors
// ---------------------------------------------------------------------------

/// Extract the single `Atom` from a `Term::Atom`.
pub(crate) fn expect_atom(t: &Term, ctx: &'static str) -> Result<Atom, ReplyParseError> {
    match t {
        Term::Atom(a) => Ok(a.clone()),
        other => Err(ReplyParseError::UnexpectedShape {
            context: ctx,
            got: describe_term(other),
        }),
    }
}

/// Extract a `Pid` from a `Term::Pid`.
pub(crate) fn expect_pid(t: &Term, ctx: &'static str) -> Result<Pid, ReplyParseError> {
    match t {
        Term::Pid(p) => Ok(p.clone()),
        other => Err(ReplyParseError::UnexpectedShape {
            context: ctx,
            got: describe_term(other),
        }),
    }
}

/// Extract a non-negative integer from SmallInteger, Integer, or BigInt.
///
/// Returns `u64`. BigInt values that do not fit are rejected.
pub(crate) fn expect_nonneg_integer(t: &Term, ctx: &'static str) -> Result<u64, ReplyParseError> {
    match t {
        Term::SmallInteger(n) => Ok(u64::from(*n)),
        Term::Integer(n) if *n >= 0 => Ok(*n as u64),
        Term::BigInt(b) => {
            use rizer_etf::Sign;
            if b.sign == Sign::Negative {
                return Err(ReplyParseError::UnexpectedShape {
                    context: ctx,
                    got: TermDescription::BigInt,
                });
            }
            // Little-endian base-256; max digits for u64 is 8.
            if b.digits.len() > 8 {
                return Err(ReplyParseError::UnexpectedShape {
                    context: ctx,
                    got: TermDescription::BigInt,
                });
            }
            let mut val: u64 = 0;
            for (i, &byte) in b.digits.iter().enumerate() {
                val |= (byte as u64) << (i * 8);
            }
            Ok(val)
        }
        other => Err(ReplyParseError::UnexpectedShape {
            context: ctx,
            got: describe_term(other),
        }),
    }
}

/// Extract any integer (signed) from SmallInteger, Integer, or BigInt.
///
/// Returns `i64`. BigInt values that do not fit in i64 are rejected.
pub(crate) fn expect_integer(t: &Term, ctx: &'static str) -> Result<i64, ReplyParseError> {
    match t {
        Term::SmallInteger(n) => Ok(i64::from(*n)),
        Term::Integer(n) => Ok(i64::from(*n)),
        Term::BigInt(b) => {
            use rizer_etf::Sign;
            if b.digits.len() > 8 {
                return Err(ReplyParseError::UnexpectedShape {
                    context: ctx,
                    got: TermDescription::BigInt,
                });
            }
            let mut val: i64 = 0;
            for (i, &byte) in b.digits.iter().enumerate() {
                val |= (byte as i64) << (i * 8);
            }
            if b.sign == Sign::Negative {
                val = -val;
            }
            Ok(val)
        }
        other => Err(ReplyParseError::UnexpectedShape {
            context: ctx,
            got: describe_term(other),
        }),
    }
}

/// Extract a boolean from the atoms `true` or `false`.
pub(crate) fn expect_bool(t: &Term, ctx: &'static str) -> Result<bool, ReplyParseError> {
    match t {
        Term::Atom(a) if a.as_str() == "true" => Ok(true),
        Term::Atom(a) if a.as_str() == "false" => Ok(false),
        other => Err(ReplyParseError::UnexpectedShape {
            context: ctx,
            got: describe_term(other),
        }),
    }
}

/// Extract a tuple of exactly `n` elements.
pub(crate) fn expect_tuple<'a>(
    t: &'a Term,
    n: usize,
    ctx: &'static str,
) -> Result<&'a [Term], ReplyParseError> {
    match t {
        Term::Tuple(elems) if elems.len() == n => Ok(elems),
        Term::Tuple(elems) => Err(ReplyParseError::UnexpectedShape {
            context: ctx,
            got: TermDescription::Tuple { arity: elems.len() },
        }),
        other => Err(ReplyParseError::UnexpectedShape {
            context: ctx,
            got: describe_term(other),
        }),
    }
}

/// Collect a proper list (including nil) into a `Vec<&Term>`.
///
/// OTP's empty list can arrive as either `Term::Nil` or
/// `Term::List { elements: [], tail: Box::new(Term::Nil) }`.
/// Both are treated as the empty list.
pub(crate) fn expect_list<'a>(
    t: &'a Term,
    ctx: &'static str,
) -> Result<Vec<&'a Term>, ReplyParseError> {
    match t {
        Term::Nil => Ok(Vec::new()),
        Term::List { elements, tail } => {
            // Reject improper lists.
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(ReplyParseError::UnexpectedShape {
                    context: ctx,
                    got: TermDescription::List {
                        length: elements.len(),
                    },
                });
            }
            Ok(elements.iter().collect())
        }
        other => Err(ReplyParseError::UnexpectedShape {
            context: ctx,
            got: describe_term(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// String helpers
// ---------------------------------------------------------------------------

/// Decode an OTP string into a Rust `String`.
///
/// OTP strings on the wire arrive as:
/// - `Term::Binary(bytes)` -- the most common path; UTF-8 bytes.
/// - `Term::List { elements, tail: Nil }` where each element is
///   `Term::SmallInteger(byte)` -- the charlist shape (Latin-1 codepoints).
/// - `Term::Nil` -- an empty string.
///
/// Both valid UTF-8 and valid Latin-1 input produce a UTF-8 `String`.
/// Invalid byte sequences return `ReplyParseError::EncodingMismatch`.
pub(crate) fn decode_string(t: &Term, ctx: &'static str) -> Result<String, ReplyParseError> {
    match t {
        Term::Binary(bytes) => String::from_utf8(bytes.clone())
            .map_err(|_| ReplyParseError::EncodingMismatch { context: ctx }),
        Term::Nil => Ok(String::new()),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(ReplyParseError::EncodingMismatch { context: ctx });
            }
            // Charlist: each element must be a SmallInteger (latin-1 codepoint).
            let mut bytes = Vec::with_capacity(elements.len());
            for elem in elements {
                match elem {
                    Term::SmallInteger(b) => bytes.push(*b),
                    Term::Integer(n) if *n >= 0 && *n <= 255 => bytes.push(*n as u8),
                    _ => {
                        return Err(ReplyParseError::EncodingMismatch { context: ctx });
                    }
                }
            }
            // Latin-1 -> UTF-8: each byte <= 127 is the same codepoint;
            // bytes 128-255 need two UTF-8 bytes.
            let mut s = String::with_capacity(bytes.len());
            for b in bytes {
                s.push(b as char);
            }
            Ok(s)
        }
        other => Err(ReplyParseError::UnexpectedShape {
            context: ctx,
            got: describe_term(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// badrpc detector
// ---------------------------------------------------------------------------

/// Check if a reply term is `{badrpc, Reason}` and extract the reason.
///
/// Returns `Some(reason_term)` if the shape matches, `None` otherwise.
pub(crate) fn is_badrpc(t: &Term) -> Option<Term> {
    let Term::Tuple(elems) = t else {
        return None;
    };
    if elems.len() != 2 {
        return None;
    }
    let Term::Atom(tag) = &elems[0] else {
        return None;
    };
    if tag.as_str() != "badrpc" {
        return None;
    }
    Some(elems[1].clone())
}

// ---------------------------------------------------------------------------
// NodeName parser
// ---------------------------------------------------------------------------

/// Parse a `Term::Atom` into a `rizer_symbols::NodeName`.
pub(crate) fn parse_node_name(
    t: &Term,
    ctx: &'static str,
) -> Result<rizer_symbols::NodeName, ReplyParseError> {
    let atom = expect_atom(t, ctx)?;
    rizer_symbols::NodeName::parse(atom.as_str()).map_err(|_| ReplyParseError::UnexpectedShape {
        context: ctx,
        got: TermDescription::Atom(atom.as_str().to_owned()),
    })
}
