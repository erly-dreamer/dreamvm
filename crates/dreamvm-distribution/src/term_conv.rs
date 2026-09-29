//! Selected owned-term to `erly_etf::Term` conversion.
//!
//! The canonical conversion lives in `dreamvm-etf` so the
//! `erlang:term_to_binary/1,2` /
//! `binary_to_term/1,2` BIFs in `dreamvm-bif-erlang` can reach it
//! without an upward dependency.
//!
//! This module maps [`dreamvm_etf::EtfError`] into [`DistError`] and delegates
//! outbound owned-term conversion to `dreamvm-etf`. Inbound distribution
//! messages compile destination-owned recipes in the router.
//!
//! # Atom-cap error handling
//!
//! When inbound ETF admission exceeds the atom cap, the error surfaces as
//! [`DistError::AtomCapExceeded`] rather than `UnsupportedTermShape`. The
//! distribution receive loop (`PeerConnection::route_events_to_inbox`) checks for this
//! variant and closes the connection, emitting a `tracing::warn!` with the peer
//! name before doing so. This prevents a flooding peer from exhausting the
//! atom table silently.

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
#[cfg(feature = "term-heap-kernel-migration")]
use erly_etf::Term as EtfTerm;

use crate::error::DistError;

#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use dreamvm_etf::{SelectedOwnedEtfEncodeProgress, SelectedOwnedEtfEncodeSession};

impl From<dreamvm_etf::EtfError> for DistError {
    fn from(e: dreamvm_etf::EtfError) -> Self {
        match e {
            dreamvm_etf::EtfError::UnsupportedTermShape { reason } => {
                DistError::UnsupportedTermShape { reason }
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            dreamvm_etf::EtfError::OwnedTermProjection { reason } => {
                DistError::OwnedTermProjection { reason }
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

/// Consume one selected immutable term into the generic ETF tree.
///
/// The connection that owns the outbound operation calls this after routing
/// checks. Conversion never installs the value into a temporary process heap
/// and retires the supplied owner on every result.
///
/// # Errors
///
/// Returns a typed distribution conversion error for unsupported wire shapes,
/// MagicRef publication failures, or a rejected sealed semantic projection.
#[doc(hidden)]
#[cfg(feature = "term-heap-kernel-migration")]
pub fn owned_to_etf(term: OwnedTerm) -> Result<EtfTerm, DistError> {
    Ok(dreamvm_etf::owned_to_etf(term)?)
}
