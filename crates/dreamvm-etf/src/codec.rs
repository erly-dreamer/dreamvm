//! The `term_to_binary` / `binary_to_term` external-format codec.
//!
//! These wrap the [`crate::conv`] conversion with erly-etf's
//! `encode_with_prefix` / `decode_with_prefix`, producing and consuming the
//! 131-version-prefixed external term format that OTP's
//! `erlang:term_to_binary/1,2` and `erlang:binary_to_term/1,2` use.
//!
//! No `AtomTable` is threaded through: an `AtomIndex` carries its canonical
//! `erly_symbols::Atom` (ADR 0004), so encoding reads the atom name straight
//! from the term and decoding rebuilds atoms from their canonical identity
//! (`AtomIndex::pack(a, 0, 0)`). Atom equality, ordering, and MFA dispatch all
//! key off the canonical `Atom`, so a decoded atom behaves identically to a
//! table-interned one. This is what lets the codec run inside the plain
//! `BifFn` shim (which has no atom table in scope).
//!
//! OTP source: `erts/emulator/beam/external.c` `term_to_binary_1` /
//! `binary_to_term_1`. The leading `131` byte is `VERSION_MAGIC`
//! (`erts/emulator/beam/external.h`).

use dreamvm_term::Term;
use erly_etf::{decode_with_prefix, encode_with_prefix};

use crate::conv::{dream_to_etf_unindexed, etf_to_dream_unindexed};
use crate::error::EtfError;

/// Serialise a DREAM term to the 131-prefixed external term format.
///
/// The building block for `erlang:term_to_binary/1,2`. Compression is not
/// applied -- DREAM always emits the uncompressed form. OTP decodes
/// uncompressed bytes regardless of whether `compressed` was requested on the
/// encode side, so this is a size-only divergence (see `dreamvm-bif-erlang`'s
/// `term_to_binary/2`, which documents compression as a deferred follow-up).
///
/// OTP source: `erts/emulator/beam/external.c` `erts_term_to_binary_int` ->
/// `enc_term`, prefixed with `VERSION_MAGIC` (131).
pub fn term_to_binary(term: &Term) -> Result<Vec<u8>, EtfError> {
    let etf = dream_to_etf_unindexed(term)?;
    Ok(encode_with_prefix(&etf))
}

/// Decode 131-prefixed external-format bytes into a DREAM term.
///
/// The building block for `erlang:binary_to_term/1,2`. Malformed or truncated
/// bytes (including a missing or wrong version prefix) surface as
/// [`EtfError::Decode`]; `binary_to_term` maps that to `badarg`, matching OTP.
///
/// OTP source: `erts/emulator/beam/external.c` `binary_to_term_1` ->
/// `dec_term`; a bad version byte or truncated buffer yields `badarg`.
pub fn binary_to_term(bytes: &[u8]) -> Result<Term, EtfError> {
    let etf = decode_with_prefix(bytes)?;
    etf_to_dream_unindexed(&etf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::{Repr, Term};

    fn atom(name: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
    }

    /// The encoded form must carry the OTP version magic byte (131).
    #[test]
    fn carries_version_prefix() {
        let bytes = term_to_binary(&Term::from(42i64)).unwrap();
        assert_eq!(bytes[0], 131, "missing ETF version prefix");
    }

    #[test]
    fn round_trip_small_int() {
        let bytes = term_to_binary(&Term::from(7i64)).unwrap();
        assert_eq!(binary_to_term(&bytes).unwrap(), Term::from(7i64));
    }

    #[test]
    fn round_trip_atom() {
        let term = atom("hello");
        let bytes = term_to_binary(&term).unwrap();
        // Decoded atom is identity-equal to the original (canonical Atom).
        assert_eq!(binary_to_term(&bytes).unwrap(), term);
    }

    #[test]
    fn malformed_bytes_error() {
        // Empty buffer: no version byte.
        assert!(binary_to_term(&[]).is_err());
        // Wrong version byte.
        assert!(binary_to_term(&[130, 97, 1]).is_err());
        // Truncated SMALL_INTEGER_EXT (version + tag, missing the byte).
        assert!(binary_to_term(&[131, 97]).is_err());
    }

    #[test]
    fn round_trip_nested() {
        let inner = Term(Repr::Tuple(vec![Term::from(1i64), Term::from(2i64)]));
        let term = Term(Repr::Cons(Box::new((
            atom("a"),
            Term(Repr::Cons(Box::new((inner, Term(Repr::Nil))))),
        ))));
        let bytes = term_to_binary(&term).unwrap();
        assert_eq!(binary_to_term(&bytes).unwrap(), term);
    }

    /// Port terms round-trip through `term_to_binary` / `binary_to_term`.
    /// Emits V4_PORT_EXT (tag 120) via erly-etf.
    /// OTP source: `erts/emulator/beam/external.c` enc/dec_term port path.
    #[test]
    fn round_trip_port() {
        use dreamvm_term::Port as DreamPort;
        use erly_symbols::{Atom as ErlAtom, Port as ErlPort};
        let node = ErlAtom::from_utf8(b"nonode@nohost").unwrap();
        let erl_port = ErlPort::new(node, 99u64, 1u32);
        let term = Term(Repr::Port(DreamPort::new(erl_port)));
        let bytes = term_to_binary(&term).unwrap();
        // Version prefix (131) + V4_PORT_EXT tag (120)
        assert_eq!(bytes[0], 131, "missing ETF version prefix");
        assert_eq!(bytes[1], 120, "expected V4_PORT_EXT tag 120");
        let decoded = binary_to_term(&bytes).unwrap();
        assert_eq!(decoded, term, "Port round-trip via term_to_binary");
    }
}
