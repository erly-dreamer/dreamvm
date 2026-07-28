//! DREAM-Term <-> `erly_etf::Term` conversion, delegated to `dreamvm-etf`.
//!
//! The canonical conversion lives in `dreamvm-etf` so the
//! `erlang:term_to_binary/1,2` /
//! `binary_to_term/1,2` BIFs in `dreamvm-bif-erlang` can reach it
//! without an upward dependency.
//!
//! This module is a thin wrapper that delegates to `dreamvm_etf` and maps its
//! [`dreamvm_etf::EtfError`] into [`DistError`]. Decoding takes the node atom
//! table because newly received names consume that VM's atom allowance.
//! Encoding reads canonical atom identities directly from the term and needs
//! no table.
//!
//! # Atom-cap error handling
//!
//! When `etf_to_dream` fails because the atom table cap was exceeded during
//! distribution frame decoding, the error surfaces as
//! [`DistError::AtomCapExceeded`] rather than `UnsupportedTermShape`. The
//! distribution receive loop (`PeerConnection::route_events`) checks for this
//! variant and closes the connection, emitting a `tracing::warn!` with the peer
//! name before doing so. This prevents a flooding peer from exhausting the
//! atom table silently.

use dreamvm_atom_table::AtomTable;
use dreamvm_term::{Term, VmIdentityDomain};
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
            // Atom table cap exceeded during distribution ETF->DREAM conversion.
            // Mapped to AtomCapExceeded so the distribution receive loop can
            // detect this and close the connection cleanly rather than silently
            // dropping the frame. The cap value is not available at the ETF layer;
            // callers that need the cap can log it via AtomTable::len().
            //
            // OTP reference: `external.c` `erts_atom_put` -- THE_NON_VALUE when
            // table full; `erts_dist_command/3` tears down the connection.
            dreamvm_etf::EtfError::AtomTableCapExceeded => DistError::AtomCapExceeded { cap: 0 },
            // These arise only in the binary_to_term codec path, not in the
            // distribution ETF->Term conversion path. Surface as unsupported shape.
            dreamvm_etf::EtfError::SafeAtomRejected { .. }
            | dreamvm_etf::EtfError::DepthLimitExceeded { .. }
            | dreamvm_etf::EtfError::SizeLimitExceeded { .. }
            | dreamvm_etf::EtfError::WireLimitExceeded { .. }
            | dreamvm_etf::EtfError::LegacyReferenceNumberOutOfRange
            | dreamvm_etf::EtfError::MagicReferenceSave(_)
            | dreamvm_etf::EtfError::LocalExtRequiresVm
            | dreamvm_etf::EtfError::LocalExtHashMismatch
            | dreamvm_etf::EtfError::ForeignVmLocalIdentity
            | dreamvm_etf::EtfError::LocalIdentity(_) => DistError::UnsupportedTermShape {
                reason: "codec-only error surfaced during term conversion",
            },
            dreamvm_etf::EtfError::IdentityClassification(error) => {
                DistError::IdentityClassification(error)
            }
        }
    }
}

/// Convert an `erly_etf::Term` into a `dreamvm_term::Term`, interning atoms
/// into `atom_table`.
///
/// Delegates to [`dreamvm_etf::etf_to_dream`].
///
/// # Errors
///
/// Returns [`DistError::AtomCapExceeded`] when the atom table is full and the
/// frame introduces a novel atom. Returns
/// [`DistError::UnsupportedTermShape`] for ETF shapes DREAM does not model.
pub fn etf_to_dream(etf: &EtfTerm, atom_table: &AtomTable) -> Result<Term, DistError> {
    Ok(dreamvm_etf::etf_to_dream(etf, atom_table)?)
}

/// Decode a peer term under the receiving VM's exact identity policy.
///
/// Current local identities become Internal capabilities; stale and foreign
/// identities remain External.
#[doc(hidden)]
pub fn etf_to_dream_in_domain(
    etf: &EtfTerm,
    atom_table: &AtomTable,
    domain: &VmIdentityDomain,
) -> Result<Term, DistError> {
    Ok(dreamvm_etf::etf_to_dream_in_domain(
        etf, atom_table, domain, None,
    )?)
}

/// Convert a `dreamvm_term::Term` to an `erly_etf::Term` for outbound encoding.
///
/// Delegates to [`dreamvm_etf::dream_to_etf`].
///
/// # Errors
///
/// Returns [`DistError::UnsupportedTermShape`] when the input term cannot be
/// represented in ETF (e.g. `Term::NON_VALUE`).
pub fn dream_to_etf(term: &Term) -> Result<EtfTerm, DistError> {
    Ok(dreamvm_etf::dream_to_etf(term)?)
}

// ---------------------------------------------------------------------------
// Tests
//
// Exhaustive shape coverage lives in `dreamvm-etf`. These tests pin the
// distribution-facing behaviour the delegating wrapper must preserve: the
// `&AtomTable` interning contract (decoded atoms are resolvable via
// `AtomTable::by_index`) and OTP's canonical small-integer wire shape.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::{ReprView, Term};

    fn atom_table() -> AtomTable {
        AtomTable::default()
    }

    #[test]
    fn small_integer_canonicalizes() {
        // dream_to_etf must emit SmallInteger (-> SMALL_INTEGER_EXT) for
        // 0..=255 to match OTP's canonical wire shape.
        for v in [0i64, 7, 255] {
            let back = dream_to_etf(&Term::from(v)).unwrap();
            assert!(
                matches!(back, EtfTerm::SmallInteger(b) if b as i64 == v),
                "Int({v}) must encode as SmallInteger, got {back:?}"
            );
        }
        assert!(matches!(
            dream_to_etf(&Term::from(256i64)).unwrap(),
            EtfTerm::Integer(256)
        ));
    }

    #[test]
    fn atom_decode_carries_the_canonical_name() {
        // A decoded atom's identity is its canonical `erly_symbols::Atom` name
        // (ADR 0004), read directly off the projected `AtomIndex`. The Term's
        // packed index is a
        // process-global registry index, not this `AtomTable`'s index, so a
        // `by_index` lookup no longer resolves it -- the name is the observable.
        let at = atom_table();
        let etf = EtfTerm::Atom(erly_symbols::Atom::from_utf8(b"hello").unwrap());
        let dream = etf_to_dream(&etf, &at).unwrap();
        let ReprView::Atom(idx) = dream.view() else {
            panic!("expected Atom repr");
        };
        assert_eq!(idx.atom().as_str(), "hello");
    }

    #[test]
    fn nonvalue_encoding_returns_dist_error() {
        assert!(matches!(
            dream_to_etf(&Term::NON_VALUE),
            Err(DistError::UnsupportedTermShape { .. })
        ));
    }
}
