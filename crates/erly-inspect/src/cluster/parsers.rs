//! Low-level ETF `Term` destructuring helpers shared across submodules.
//!
//! Two contracts live here. The primitive extractors take a `&Term`
//! reference and either extract the requested inner value or return
//! `ReplyParseError`. The `{badrpc, Reason}` envelope helpers
//! (`is_badrpc`, `take_badrpc_reason`, `badrpc_error`) instead classify a
//! well-formed reply and return `Option`, leaving the caller free to treat
//! a badrpc as a distinct outcome rather than a decode failure;
//! `take_badrpc_reason` consumes the reason out of an owned `&mut Term`.
//! Functions are intentionally small and single-purpose so submodule
//! parsers stay readable.

use erly_etf::Term;
use erly_symbols::{Atom, Pid};

use crate::cluster::error::{ReplyParseError, TermDescription, describe_term};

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
            use erly_etf::Sign;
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

/// Extract a signed integer (`i64`) from SmallInteger, Integer, or BigInt.
///
/// Unlike [`expect_nonneg_integer`], this accepts negative values. Used for
/// `erlang:monotonic_time/0`-derived values (the
/// `ets:info(_, safe_fixed_monotonic_time)` fixation timestamp), which OTP
/// permits to be negative and which exceed the i32 range on most systems.
/// BigInt values outside the `i64` range are rejected.
pub(crate) fn expect_integer(t: &Term, ctx: &'static str) -> Result<i64, ReplyParseError> {
    match t {
        Term::SmallInteger(n) => Ok(i64::from(*n)),
        Term::Integer(n) => Ok(i64::from(*n)),
        Term::BigInt(b) => {
            use erly_etf::Sign;
            // Little-endian base-256; i64 magnitude needs at most 8 bytes.
            if b.digits.len() > 8 {
                return Err(ReplyParseError::UnexpectedShape {
                    context: ctx,
                    got: TermDescription::BigInt,
                });
            }
            let mut mag: u64 = 0;
            for (i, &byte) in b.digits.iter().enumerate() {
                mag |= (byte as u64) << (i * 8);
            }
            match b.sign {
                Sign::Positive => {
                    i64::try_from(mag).map_err(|_| ReplyParseError::UnexpectedShape {
                        context: ctx,
                        got: TermDescription::BigInt,
                    })
                }
                // The most-negative i64 (`i64::MIN`) has magnitude `i64::MAX + 1`.
                Sign::Negative if mag <= (i64::MAX as u64) + 1 => Ok((-(mag as i128)) as i64),
                Sign::Negative => Err(ReplyParseError::UnexpectedShape {
                    context: ctx,
                    got: TermDescription::BigInt,
                }),
            }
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

/// Borrow the elements of a proper list (including nil).
///
/// OTP's empty list can arrive as either `Term::Nil` or
/// `Term::List { elements: [], tail: Box::new(Term::Nil) }`.
/// Both are treated as the empty list.
pub(crate) fn expect_list<'a>(
    t: &'a Term,
    ctx: &'static str,
) -> Result<&'a [Term], ReplyParseError> {
    match t {
        Term::Nil => Ok(&[]),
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
            Ok(elements)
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
/// Returns `Some(&reason_term)` if the shape matches, `None` otherwise.
///
/// Delegates to the canonical implementation in `erly_dist::rpc::is_badrpc`.
pub(crate) fn is_badrpc(t: &Term) -> Option<&Term> {
    crate::deps::erly_rpc::is_badrpc(t)
}

/// Move the reason out of an owned `{badrpc, Reason}` reply.
///
/// The consuming companion of [`is_badrpc`], for decoders that own their
/// reply and retain the reason. Delegates to the canonical implementation
/// in `erly_dist::rpc::take_badrpc_reason`.
pub(crate) fn take_badrpc_reason(t: &mut Term) -> Option<Term> {
    crate::deps::erly_rpc::take_badrpc_reason(t)
}

/// Classify a `{badrpc, Reason}` reply without treating it as malformed.
pub(crate) fn badrpc_error(t: &Term, context: &'static str) -> Option<ReplyParseError> {
    is_badrpc(t).map(|reason| ReplyParseError::BadRpc {
        context,
        reason: describe_term(reason),
    })
}

// ---------------------------------------------------------------------------
// NodeName parser
// ---------------------------------------------------------------------------

/// Parse a `Term::Atom` into a `erly_symbols::NodeName`.
///
/// Borrows the atom rather than going through [`expect_atom`]: the name is
/// only ever read as `&str` here, so cloning the `Arc<str>` behind the atom
/// once per list element would be work with no consumer.
pub(crate) fn parse_node_name(
    t: &Term,
    ctx: &'static str,
) -> Result<erly_symbols::NodeName, ReplyParseError> {
    let Term::Atom(atom) = t else {
        return Err(ReplyParseError::UnexpectedShape {
            context: ctx,
            got: describe_term(t),
        });
    };
    erly_symbols::NodeName::parse(atom.as_str()).map_err(|source| ReplyParseError::BadNodeName {
        context: ctx,
        name: atom.as_str().to_owned(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_badrpc_extracts_reason_atom() {
        let t = Term::Tuple(vec![
            Term::Atom(Atom::known("badrpc")),
            Term::Atom(Atom::known("nodedown")),
        ]);
        let reason = is_badrpc(&t).expect("badrpc tuple should match");
        assert!(matches!(reason, Term::Atom(a) if a.as_str() == "nodedown"));
    }

    #[test]
    fn is_badrpc_extracts_reason_tuple() {
        // {badrpc, {EXIT, normal}} -- the reason can be any term.
        let inner = Term::Tuple(vec![
            Term::Atom(Atom::known("EXIT")),
            Term::Atom(Atom::known("normal")),
        ]);
        let t = Term::Tuple(vec![Term::Atom(Atom::known("badrpc")), inner.clone()]);
        let reason = is_badrpc(&t).expect("badrpc with tuple reason should match");
        assert_eq!(reason, &inner);
    }

    #[test]
    fn is_badrpc_rejects_non_tuple() {
        assert!(is_badrpc(&Term::Atom(Atom::known("badrpc"))).is_none());
        assert!(is_badrpc(&Term::SmallInteger(7)).is_none());
        assert!(is_badrpc(&Term::Nil).is_none());
    }

    #[test]
    fn is_badrpc_rejects_wrong_arity() {
        let single = Term::Tuple(vec![Term::Atom(Atom::known("badrpc"))]);
        assert!(is_badrpc(&single).is_none());
        let triple = Term::Tuple(vec![
            Term::Atom(Atom::known("badrpc")),
            Term::Nil,
            Term::Nil,
        ]);
        assert!(is_badrpc(&triple).is_none());
    }

    #[test]
    fn is_badrpc_rejects_wrong_tag() {
        let t = Term::Tuple(vec![
            Term::Atom(Atom::known("ok")),
            Term::Atom(Atom::known("done")),
        ]);
        assert!(is_badrpc(&t).is_none());
    }

    #[test]
    fn is_badrpc_rejects_non_atom_tag() {
        let t = Term::Tuple(vec![Term::SmallInteger(7), Term::Atom(Atom::known("done"))]);
        assert!(is_badrpc(&t).is_none());
    }

    fn bigint(sign: erly_etf::Sign, mag: u64) -> Term {
        let mut digits: Vec<u8> = mag.to_le_bytes().to_vec();
        while digits.len() > 1 && digits.last() == Some(&0) {
            digits.pop();
        }
        Term::BigInt(erly_etf::BigInt { sign, digits })
    }

    #[test]
    fn expect_integer_small_and_i32() {
        assert_eq!(expect_integer(&Term::SmallInteger(42), "ctx").unwrap(), 42);
        assert_eq!(expect_integer(&Term::Integer(-7), "ctx").unwrap(), -7);
        assert_eq!(
            expect_integer(&Term::Integer(i32::MIN), "ctx").unwrap(),
            i32::MIN as i64
        );
    }

    #[test]
    fn expect_integer_bigint_both_signs() {
        use erly_etf::Sign;
        let v = 1_000_000_000_000u64;
        assert_eq!(
            expect_integer(&bigint(Sign::Positive, v), "ctx").unwrap(),
            1_000_000_000_000
        );
        assert_eq!(
            expect_integer(&bigint(Sign::Negative, v), "ctx").unwrap(),
            -1_000_000_000_000
        );
    }

    #[test]
    fn expect_integer_i64_min_and_max() {
        use erly_etf::Sign;
        assert_eq!(
            expect_integer(&bigint(Sign::Positive, i64::MAX as u64), "ctx").unwrap(),
            i64::MAX
        );
        // i64::MIN has magnitude i64::MAX + 1; the boundary must be accepted.
        assert_eq!(
            expect_integer(&bigint(Sign::Negative, (i64::MAX as u64) + 1), "ctx").unwrap(),
            i64::MIN
        );
    }

    #[test]
    fn expect_integer_rejects_out_of_range() {
        use erly_etf::Sign;
        // The nearest rejected magnitude on each side of each accepted
        // boundary: positive above i64::MAX, negative beyond i64::MIN
        // (magnitude i64::MAX + 1 is accepted as i64::MIN).
        assert!(expect_integer(&bigint(Sign::Positive, (i64::MAX as u64) + 1), "ctx").is_err());
        assert!(expect_integer(&bigint(Sign::Negative, (i64::MAX as u64) + 2), "ctx").is_err());
        // Far larger magnitudes are rejected as well.
        assert!(expect_integer(&bigint(Sign::Positive, u64::MAX), "ctx").is_err());
        assert!(expect_integer(&bigint(Sign::Negative, u64::MAX), "ctx").is_err());
    }

    #[test]
    fn expect_integer_rejects_non_integer() {
        assert!(expect_integer(&Term::Atom(Atom::known("nope")), "ctx").is_err());
    }
}
