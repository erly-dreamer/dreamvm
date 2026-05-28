//! DREAM-Term <-> `erly_etf::Term` conversion, delegated to `dreamvm-etf`.
//!
//! The canonical conversion lived here through v0.4 but has moved down to
//! `dreamvm-etf` (layer 5) so the `erlang:term_to_binary/1,2` /
//! `binary_to_term/1,2` BIFs in `dreamvm-bif-erlang` (layer 6) can reach it
//! without an upward dependency (B.5).
//!
//! This module is now a thin wrapper that delegates to `dreamvm_etf` and maps
//! its [`dreamvm_etf::EtfError`] into [`DistError`], keeping the distribution
//! call sites (`client.rs`, `router.rs`) and the
//! `etf_cross_version_roundtrip` test unchanged. The wrapper preserves the
//! `&AtomTable` signature: decoded atoms are interned into the node atom table
//! exactly as before, which the distribution mailbox path relies on.
//!
//! The map shapes this module previously rejected (`UnsupportedTermShape`) now
//! convert through `dreamvm-etf` -- a strictly additive widening, since OTP
//! treats maps as distributable. No distribution test asserted the old reject
//! behaviour.

use dreamvm_atom_table::AtomTable;
use dreamvm_term::Term;
use erly_etf::Term as EtfTerm;

use crate::error::DistError;

impl From<dreamvm_etf::EtfError> for DistError {
    fn from(e: dreamvm_etf::EtfError) -> Self {
        match e {
            dreamvm_etf::EtfError::UnsupportedTermShape { reason } => {
                DistError::UnsupportedTermShape { reason }
            }
            // A malformed-bytes error cannot arise on this path: it converts an
            // already-decoded `erly_etf::Term`, not raw bytes. Surface it as an
            // unsupported shape rather than inventing a new DistError variant.
            dreamvm_etf::EtfError::Decode(_) => DistError::UnsupportedTermShape {
                reason: "ETF decode error surfaced during term conversion",
            },
        }
    }
}

/// Convert an `erly_etf::Term` into a `dreamvm_term::Term`, interning atoms
/// into `atom_table`.
///
/// Delegates to [`dreamvm_etf::etf_to_dream`].
pub fn etf_to_dream(etf: &EtfTerm, atom_table: &AtomTable) -> Result<Term, DistError> {
    Ok(dreamvm_etf::etf_to_dream(etf, atom_table)?)
}

/// Convert a `dreamvm_term::Term` to an `erly_etf::Term` for outbound encoding.
///
/// Delegates to [`dreamvm_etf::dream_to_etf`].
pub fn dream_to_etf(term: &Term, atom_table: &AtomTable) -> Result<EtfTerm, DistError> {
    Ok(dreamvm_etf::dream_to_etf(term, atom_table)?)
}

// ---------------------------------------------------------------------------
// Tests
//
// Exhaustive shape coverage lives in `dreamvm-etf`. These tests pin the
// distribution-facing behaviour the delegating wrapper must preserve: the
// `&AtomTable` interning contract (decoded atoms are resolvable via
// `AtomTable::by_index`) and the `small_integer_canonicalizes` DRIFT-1 fix
// the cross-version round-trip test depends on.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::{Repr, Term};

    fn atom_table() -> AtomTable {
        AtomTable::default()
    }

    #[test]
    fn small_integer_canonicalizes() {
        // dream_to_etf must emit SmallInteger (-> SMALL_INTEGER_EXT) for
        // 0..=255 to match OTP's canonical wire shape (DRIFT 1 fix).
        let at = atom_table();
        for v in [0i64, 7, 255] {
            let back = dream_to_etf(&Term::from(v), &at).unwrap();
            assert!(
                matches!(back, EtfTerm::SmallInteger(b) if b as i64 == v),
                "Int({v}) must encode as SmallInteger, got {back:?}"
            );
        }
        assert!(matches!(
            dream_to_etf(&Term::from(256i64), &at).unwrap(),
            EtfTerm::Integer(256)
        ));
    }

    #[test]
    fn atom_decode_is_interned_in_table() {
        // The wrapper must intern decoded atoms so the resulting index resolves
        // via `AtomTable::by_index` -- the property the cross-version test and
        // the mailbox path rely on.
        let at = atom_table();
        let etf = EtfTerm::Atom(erly_symbols::Atom::from_utf8(b"hello").unwrap());
        let dream = etf_to_dream(&etf, &at).unwrap();
        let Repr::Atom(ref idx) = dream.0 else {
            panic!("expected Atom repr");
        };
        assert_eq!(at.by_index(idx.clone()).unwrap().as_ref(), "hello");
    }

    #[test]
    fn nonvalue_encoding_returns_dist_error() {
        let at = atom_table();
        assert!(matches!(
            dream_to_etf(&Term(Repr::NonValue), &at),
            Err(DistError::UnsupportedTermShape { .. })
        ));
    }
}
