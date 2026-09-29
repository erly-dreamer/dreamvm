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

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{Term, VmIdentityDomain};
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn etf_to_dream(etf: &EtfTerm, atom_table: &AtomTable) -> Result<Term, DistError> {
    Ok(dreamvm_etf::etf_to_dream(etf, atom_table)?)
}

/// Decode a peer term under the receiving VM's exact identity policy.
///
/// Current local identities become Internal capabilities; stale and foreign
/// identities remain External.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn dream_to_etf(term: &Term) -> Result<EtfTerm, DistError> {
    Ok(dreamvm_etf::dream_to_etf(term)?)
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
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn owned_to_etf(term: OwnedTerm) -> Result<EtfTerm, DistError> {
    Ok(dreamvm_etf::owned_to_etf(term)?)
}

// ---------------------------------------------------------------------------
// Tests
//
// Exhaustive shape coverage lives in `dreamvm-etf`. These tests pin the
// distribution-facing behaviour the delegating wrapper must preserve: the
// `&AtomTable` interning contract (decoded atoms are resolvable via
// `AtomTable::by_index`) and OTP's canonical small-integer wire shape.
// ---------------------------------------------------------------------------

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use dreamvm_resources::{
        ErasedNativeResource, NativeResourceArc, NativeResourceDomain, NativeResourceRegistration,
        NativeResourceTransaction,
    };
    use dreamvm_term::{
        NodeIdentityReservation, ReprView, Term, VmIdentityIncarnationToken, VmIdentityRuntimeOwner,
    };
    use erly_symbols::NodeName;
    use std::sync::Arc;

    fn atom_table() -> AtomTable {
        AtomTable::default()
    }

    fn distributed_domain(
        node: &str,
        creation: u32,
    ) -> (VmIdentityDomain, VmIdentityIncarnationToken) {
        let domain = VmIdentityDomain::new();
        let token = domain.begin_distribution_incarnation().unwrap();
        let mut reservation =
            NodeIdentityReservation::exact(NodeName::parse(node).unwrap(), creation).unwrap();
        domain
            .activate_distribution(&token, &mut reservation)
            .unwrap();
        (domain, token)
    }

    #[derive(Debug)]
    struct GenericDistResource(u32);

    fn resource_term(
        domain: &VmIdentityDomain,
        words: [u32; 3],
    ) -> (NativeResourceArc<GenericDistResource>, Term) {
        let resource_domain = Arc::new(NativeResourceDomain::new());
        resource_domain.bind_identity_domain(domain);
        let mut transaction =
            NativeResourceTransaction::new("generic_dist_resource", "distribution-tests");
        transaction
            .register(
                NativeResourceRegistration::new::<GenericDistResource>()
                    .with_name("generic_dist_resource"),
            )
            .unwrap();
        let set = Arc::new(
            transaction
                .finish()
                .bind_to_domain(resource_domain, "generic_dist_resource"),
        );
        let reference = domain.mint_magic_ref(words).unwrap();
        let resource = NativeResourceArc::new(
            GenericDistResource(73),
            set.lease_for::<GenericDistResource>().unwrap(),
            reference.clone(),
        )
        .unwrap();
        let erased = resource.erase();
        let term = Term::magic_reference(reference, erased.magic_payload());
        (resource, term)
    }

    fn decoded_resource(term: &Term) -> Option<&ErasedNativeResource> {
        term.magic_payload()
            .and_then(|payload| payload.downcast_ref::<ErasedNativeResource>())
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

    #[test]
    fn generic_distribution_round_trip_recovers_only_a_live_same_vm_resource() {
        let atoms = atom_table();
        let (domain, _token) = distributed_domain("generic-resource@dist.test", 7);
        let (resource, source) = resource_term(&domain, [19, 1 << 17, 23]);

        // This is the generic DREAM -> erly tree -> distribution bytes path.
        let outbound = dream_to_etf(&source).unwrap();
        let bytes = erly_etf::encode_with_prefix(&outbound);
        let received_tree = erly_etf::decode_with_prefix(&bytes).unwrap();
        let received = etf_to_dream_in_domain(&received_tree, &atoms, &domain).unwrap();
        assert!(resource.same_erased_allocation(
            decoded_resource(&received).expect("same-VM receive recovers the allocation")
        ));

        // A peer may return a received term through the same generic encoder.
        let returned_tree = dream_to_etf(&received).unwrap();
        let returned_bytes = erly_etf::encode_with_prefix(&returned_tree);
        let returned_tree = erly_etf::decode_with_prefix(&returned_bytes).unwrap();
        let returned = etf_to_dream_in_domain(&returned_tree, &atoms, &domain).unwrap();
        assert!(resource.same_erased_allocation(
            decoded_resource(&returned).expect("same-VM re-encode and return recovers")
        ));
        assert_eq!(resource.0, 73);

        let raw = etf_to_dream(&received_tree, &atoms).unwrap();
        assert!(
            raw.magic_payload().is_none(),
            "context-free generic conversion must remain an ordinary reference"
        );
        let foreign_domain = VmIdentityDomain::new();
        let foreign = etf_to_dream_in_domain(&received_tree, &atoms, &foreign_domain).unwrap();
        assert!(
            foreign.magic_payload().is_none(),
            "a foreign VM cannot recover the allocation"
        );

        drop(returned);
        drop(received);
        drop(source);
        drop(resource);
        let expired = etf_to_dream_in_domain(&received_tree, &atoms, &domain).unwrap();
        assert!(
            expired.magic_payload().is_none(),
            "distribution bytes and generic trees cannot own or resurrect the allocation"
        );
    }

    #[test]
    fn generic_distribution_recovery_rejects_stale_restart_and_terminal_identity() {
        let atoms = atom_table();
        let node = "generic-restart@dist.test";
        let (domain, first_token) = distributed_domain(node, 11);
        let (resource, source) = resource_term(&domain, [29, 1 << 17, 31]);
        let first_tree = dream_to_etf(&source).unwrap();

        domain.finish_distribution_stop(first_token).unwrap();
        let second_token = domain.begin_distribution_incarnation().unwrap();
        let mut second =
            NodeIdentityReservation::exact(NodeName::parse(node).unwrap(), 12).unwrap();
        domain
            .activate_distribution(&second_token, &mut second)
            .unwrap();

        let stale = etf_to_dream_in_domain(&first_tree, &atoms, &domain).unwrap();
        assert!(
            stale.magic_payload().is_none(),
            "an earlier distribution incarnation remains external after restart"
        );

        let current_tree = dream_to_etf(&source).unwrap();
        let current = etf_to_dream_in_domain(&current_tree, &atoms, &domain).unwrap();
        assert!(resource.same_erased_allocation(
            decoded_resource(&current).expect("the current incarnation still recovers")
        ));

        let owner = VmIdentityRuntimeOwner::new(domain.clone());
        drop(owner);
        assert!(
            etf_to_dream_in_domain(&current_tree, &atoms, &domain).is_err(),
            "an exact-current reference is rejected after terminal VM teardown"
        );
    }
}
