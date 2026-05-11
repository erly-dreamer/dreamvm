//! Diagnostic helpers for describing and converting `Term` values.
//!
//! Shared across the phase-9.5 BIF-wrapper crates so each one does not
//! carry its own copy of the same shape-description enum and integer
//! extractor. Consolidation point per the "3rd use earns consideration"
//! rule in `docs/stewardship/simplicity.md`.

use crate::term::{BigInt, Sign, Term};
use rizer_symbols::Atom;

// ---------------------------------------------------------------------------
// TermDescription
// ---------------------------------------------------------------------------

/// A thin, cloneable description of an unexpected `Term` shape.
///
/// Carries enough information for a useful error message without cloning
/// potentially-large sub-trees. Used by the phase-9.5 BIF-wrapper codec
/// crates to populate error variants that describe a mismatched term.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TermDescription {
    /// An atom with the given string value.
    #[error("atom `{0}`")]
    Atom(String),
    /// A small integer or 32-bit integer with the given value.
    #[error("integer {0}")]
    Integer(i64),
    /// A tuple of the given arity.
    #[error("tuple/{0}")]
    Tuple(usize),
    /// A list with the given head length.
    #[error("list({length})")]
    List {
        /// Number of elements in the list head.
        length: usize,
    },
    /// A pid.
    #[error("pid")]
    Pid,
    /// A port.
    #[error("port")]
    Port,
    /// An Erlang map with the given entry count.
    #[error("map({entries})")]
    Map {
        /// Number of key-value pairs in the map.
        entries: usize,
    },
    /// A binary with the given byte count.
    #[error("binary({bytes})")]
    Binary {
        /// Number of bytes in the binary.
        bytes: usize,
    },
    /// Any other shape not categorised above.
    ///
    /// Includes `BigInt` values: they are out-of-range for the `Integer(i64)`
    /// descriptor, and "integer 0" would mislead. `BigInt` appears only in
    /// pathological replies (e.g. a BigInt where a Pid was expected), so
    /// `OtherShape` is the correct diagnostic here.
    #[error("other term shape")]
    OtherShape,
}

/// Produce a [`TermDescription`] from any `Term`.
///
/// `BigInt` maps to `OtherShape`. See the `OtherShape` variant doc for the
/// reasoning.
pub fn describe_term(t: &Term) -> TermDescription {
    match t {
        Term::Atom(a) => TermDescription::Atom(a.as_str().to_owned()),
        Term::SmallInteger(n) => TermDescription::Integer(*n as i64),
        Term::Integer(n) => TermDescription::Integer(*n as i64),
        // BigInts are out-of-range for the i64-typed Integer descriptor.
        // Reporting "integer 0" would actively lie in error messages.
        // They appear here only in pathological replies (a BigInt where a
        // Pid was expected, for instance), so OtherShape is correct.
        Term::BigInt(_) => TermDescription::OtherShape,
        Term::Tuple(elems) => TermDescription::Tuple(elems.len()),
        Term::List { elements, .. } => TermDescription::List {
            length: elements.len(),
        },
        Term::Nil => TermDescription::List { length: 0 },
        Term::Pid(_) => TermDescription::Pid,
        Term::Port(_) => TermDescription::Port,
        Term::Map(pairs) => TermDescription::Map {
            entries: pairs.len(),
        },
        Term::Binary(bytes) => TermDescription::Binary { bytes: bytes.len() },
        Term::BitBinary(bb) => TermDescription::Binary {
            bytes: bb.bytes().len(),
        },
        _ => TermDescription::OtherShape,
    }
}

// ---------------------------------------------------------------------------
// etf_map_get_atom_strict
// ---------------------------------------------------------------------------

/// Look up `key` in an atom-keyed ETF map, distinguishing key-absent from
/// wrong-type-value.
///
/// - `Ok(None)` -- no pair whose key is an atom matching `key`.
/// - `Ok(Some(atom))` -- key present and value is an atom.
/// - `Err(TermDescription)` -- key present but value is not an atom.
///   Carries `describe_term(value)` for diagnostic messages.
///
/// Non-atom keys in `pairs` are skipped; only `Term::Atom(k)` with
/// `k.as_str() == key` is considered a match.
pub fn etf_map_get_atom_strict(
    pairs: &[(Term, Term)],
    key: &str,
) -> Result<Option<Atom>, TermDescription> {
    for (k, v) in pairs {
        if let Term::Atom(ka) = k
            && ka.as_str() == key
        {
            return match v {
                Term::Atom(va) => Ok(Some(va.clone())),
                other => Err(describe_term(other)),
            };
        }
    }
    Ok(None)
}

// ---------------------------------------------------------------------------
// term_to_u64
// ---------------------------------------------------------------------------

/// Extract a non-negative integer from a `Term`, returning `None` for any
/// other shape or for negative values.
///
/// Handles all three integer variants:
/// - `SmallInteger(u8)` -- always non-negative.
/// - `Integer(i32)` -- non-negative range only.
/// - `BigInt` -- positive, fits in 8 digits (64-bit range).
///
/// `None` is returned for negative `Integer`, negative `BigInt`, `BigInt`
/// values that exceed `u64::MAX`, or any non-integer term shape.
pub fn term_to_u64(t: &Term) -> Option<u64> {
    match t {
        Term::SmallInteger(n) => Some(u64::from(*n)),
        Term::Integer(n) => u64::try_from(*n).ok(),
        Term::BigInt(b) => bigint_to_u64(b),
        _ => None,
    }
}

/// Convert a [`BigInt`] to `u64` if it is non-negative and fits.
fn bigint_to_u64(b: &BigInt) -> Option<u64> {
    if b.sign == Sign::Negative {
        return None;
    }
    if b.digits.len() > 8 {
        return None;
    }
    let mut val: u64 = 0;
    for (i, &byte) in b.digits.iter().enumerate() {
        val |= u64::from(byte) << (i * 8);
    }
    Some(val)
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::{BigInt, Sign, Term};
    use rizer_symbols::{Atom, Pid};

    fn known_atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).unwrap()
    }

    // ---- describe_term ----

    #[test]
    fn describe_atom() {
        let t = Term::Atom(known_atom("hello"));
        assert_eq!(describe_term(&t), TermDescription::Atom("hello".to_owned()));
    }

    #[test]
    fn describe_small_integer() {
        let t = Term::SmallInteger(42);
        assert_eq!(describe_term(&t), TermDescription::Integer(42));
    }

    #[test]
    fn describe_integer() {
        let t = Term::Integer(-7);
        assert_eq!(describe_term(&t), TermDescription::Integer(-7));
    }

    #[test]
    fn describe_bigint_is_other_shape() {
        // BigInt maps to OtherShape regardless of magnitude; Integer(0)
        // would lie in error messages.
        let big = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0, 0, 0, 0, 2], // 2^32
        });
        assert_eq!(describe_term(&big), TermDescription::OtherShape);
    }

    #[test]
    fn describe_tuple() {
        let t = Term::Tuple(vec![Term::SmallInteger(1), Term::SmallInteger(2)]);
        assert_eq!(describe_term(&t), TermDescription::Tuple(2));
    }

    #[test]
    fn describe_list() {
        let t = Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::Nil),
        };
        assert_eq!(describe_term(&t), TermDescription::List { length: 1 });
    }

    #[test]
    fn describe_nil() {
        assert_eq!(
            describe_term(&Term::Nil),
            TermDescription::List { length: 0 }
        );
    }

    #[test]
    fn describe_pid() {
        let node = known_atom("nonode@nohost");
        let t = Term::Pid(Pid::new(node, 0, 0, 1));
        assert_eq!(describe_term(&t), TermDescription::Pid);
    }

    #[test]
    fn describe_port() {
        use rizer_symbols::Port;
        let node = known_atom("nonode@nohost");
        let t = Term::Port(Port::new(node, 1, 1));
        assert_eq!(describe_term(&t), TermDescription::Port);
    }

    #[test]
    fn describe_map() {
        let t = Term::Map(vec![
            (Term::SmallInteger(1), Term::SmallInteger(2)),
            (Term::SmallInteger(3), Term::SmallInteger(4)),
        ]);
        assert_eq!(describe_term(&t), TermDescription::Map { entries: 2 });
    }

    #[test]
    fn describe_binary() {
        let t = Term::Binary(vec![0, 1, 2, 3]);
        assert_eq!(describe_term(&t), TermDescription::Binary { bytes: 4 });
    }

    #[test]
    fn describe_float_is_other_shape() {
        use crate::term::EtfFloat;
        let t = Term::Float(EtfFloat::try_from(1.5_f64).unwrap());
        assert_eq!(describe_term(&t), TermDescription::OtherShape);
    }

    #[test]
    fn term_description_display_variants() {
        assert_eq!(
            TermDescription::Atom("foo".into()).to_string(),
            "atom `foo`"
        );
        assert_eq!(TermDescription::Integer(42).to_string(), "integer 42");
        assert_eq!(TermDescription::Tuple(3).to_string(), "tuple/3");
        assert_eq!(TermDescription::List { length: 2 }.to_string(), "list(2)");
        assert_eq!(TermDescription::Map { entries: 4 }.to_string(), "map(4)");
        assert_eq!(
            TermDescription::Binary { bytes: 8 }.to_string(),
            "binary(8)"
        );
        assert_eq!(TermDescription::Pid.to_string(), "pid");
        assert_eq!(TermDescription::Port.to_string(), "port");
        assert_eq!(TermDescription::OtherShape.to_string(), "other term shape");
    }

    // ---- etf_map_get_atom_strict ----

    #[test]
    fn map_get_atom_strict_empty_pairs_is_ok_none() {
        let result = etf_map_get_atom_strict(&[], "started");
        assert_eq!(result, Ok(None));
    }

    #[test]
    fn map_get_atom_strict_key_absent_other_keys_present_is_ok_none() {
        let pairs = vec![
            (
                Term::Atom(known_atom("name")),
                Term::Atom(known_atom("peer@host")),
            ),
            (
                Term::Atom(known_atom("name_type")),
                Term::Atom(known_atom("static")),
            ),
        ];
        let result = etf_map_get_atom_strict(&pairs, "started");
        assert_eq!(result, Ok(None));
    }

    #[test]
    fn map_get_atom_strict_key_present_value_atom_is_ok_some() {
        let pairs = vec![(
            Term::Atom(known_atom("started")),
            Term::Atom(known_atom("static")),
        )];
        let result = etf_map_get_atom_strict(&pairs, "started");
        assert_eq!(result, Ok(Some(known_atom("static"))));
    }

    #[test]
    fn map_get_atom_strict_key_present_value_integer_is_err() {
        let pairs = vec![(Term::Atom(known_atom("started")), Term::SmallInteger(42))];
        let result = etf_map_get_atom_strict(&pairs, "started");
        assert_eq!(result, Err(TermDescription::Integer(42)));
    }

    #[test]
    fn map_get_atom_strict_key_present_value_pid_is_err() {
        let node = known_atom("nonode@nohost");
        let pid = Pid::new(node, 0, 0, 1);
        let pairs = vec![(Term::Atom(known_atom("started")), Term::Pid(pid))];
        let result = etf_map_get_atom_strict(&pairs, "started");
        assert_eq!(result, Err(TermDescription::Pid));
    }

    #[test]
    fn map_get_atom_strict_non_atom_key_in_pairs_is_skipped() {
        // Integer key that happens to have a matching-looking value must not
        // be returned; only Term::Atom keys are considered.
        let pairs = vec![(Term::SmallInteger(99), Term::Atom(known_atom("static")))];
        let result = etf_map_get_atom_strict(&pairs, "99");
        assert_eq!(result, Ok(None));
    }

    // ---- term_to_u64 ----

    #[test]
    fn term_to_u64_small_integer() {
        assert_eq!(term_to_u64(&Term::SmallInteger(0)), Some(0));
        assert_eq!(term_to_u64(&Term::SmallInteger(255)), Some(255));
    }

    #[test]
    fn term_to_u64_positive_integer() {
        assert_eq!(term_to_u64(&Term::Integer(0)), Some(0));
        assert_eq!(term_to_u64(&Term::Integer(i32::MAX)), Some(i32::MAX as u64));
    }

    #[test]
    fn term_to_u64_negative_integer_is_none() {
        assert_eq!(term_to_u64(&Term::Integer(-1)), None);
        assert_eq!(term_to_u64(&Term::Integer(i32::MIN)), None);
    }

    #[test]
    fn term_to_u64_positive_bigint() {
        // 2^33 = 8589934592 -- exceeds i32::MAX, encoded as BigInt.
        let big = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0, 0, 0, 0, 2], // 2 * 256^4 = 2^33
        });
        assert_eq!(term_to_u64(&big), Some(8_589_934_592_u64));
    }

    #[test]
    fn term_to_u64_bigint_max_u64() {
        // u64::MAX = 0xFFFF...FF (8 bytes all 0xFF).
        let big = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
        });
        assert_eq!(term_to_u64(&big), Some(u64::MAX));
    }

    #[test]
    fn term_to_u64_bigint_too_large_is_none() {
        // 9 digits -- does not fit in u64.
        let big = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![1, 0, 0, 0, 0, 0, 0, 0, 1],
        });
        assert_eq!(term_to_u64(&big), None);
    }

    #[test]
    fn term_to_u64_negative_bigint_is_none() {
        let big = Term::BigInt(BigInt {
            sign: Sign::Negative,
            digits: vec![1],
        });
        assert_eq!(term_to_u64(&big), None);
    }

    #[test]
    fn term_to_u64_non_integer_is_none() {
        assert_eq!(term_to_u64(&Term::Nil), None);
        assert_eq!(term_to_u64(&Term::Atom(known_atom("foo"))), None);
    }
}
