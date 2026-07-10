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
//!
//! # Atom-cap error handling (Item 3)
//!
//! When `etf_to_dream` fails because the atom table cap was exceeded during
//! distribution frame decoding, the error surfaces as
//! [`DistError::AtomCapExceeded`] rather than `UnsupportedTermShape`. The
//! distribution receive loop (`PeerConnection::route_events`) checks for this
//! variant and closes the connection, emitting a `tracing::warn!` with the peer
//! name before doing so. This prevents a flooding peer from exhausting the
//! atom table silently.
//!
//! OTP reference: `erts/emulator/beam/external.c` `erts_atom_put` returns
//! `THE_NON_VALUE` when the table is full; the dist frame decoder propagates
//! that as a decode failure and the distribution controller tears down the
//! connection (`erts_dist_command/3`).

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
            | dreamvm_etf::EtfError::SizeLimitExceeded { .. } => DistError::UnsupportedTermShape {
                reason: "safe/limits error surfaced during term conversion (unexpected path)",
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
    use dreamvm_term::{ReprView, Term};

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
    fn atom_decode_carries_the_canonical_name() {
        // A decoded atom's identity is its canonical `erly_symbols::Atom` name
        // (ADR 0004), read directly off the projected `AtomIndex`. Post the
        // immediate-atom flip (task #40) the Term's packed index is a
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
        let at = atom_table();
        assert!(matches!(
            dream_to_etf(&Term::NON_VALUE, &at),
            Err(DistError::UnsupportedTermShape { .. })
        ));
    }
}
