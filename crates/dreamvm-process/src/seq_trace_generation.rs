//! Exact VM invalidation for the existing sequential-token carriers.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Shared scalar service owned by the VM's process directory.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct SeqTraceResetGeneration(Arc<AtomicU64>);

impl SeqTraceResetGeneration {
    pub(crate) fn new() -> Self {
        Self(Arc::new(AtomicU64::new(1)))
    }

    pub(crate) fn stamp(&self) -> SeqTraceGenerationStamp {
        SeqTraceGenerationStamp {
            service: self.clone(),
            observed: self.0.load(Ordering::Acquire),
        }
    }

    pub(crate) fn invalid_stamp(&self) -> SeqTraceGenerationStamp {
        SeqTraceGenerationStamp {
            service: self.clone(),
            observed: 0,
        }
    }

    /// Invalidate older local tokens at one checked publication point.
    ///
    /// # Errors
    ///
    /// Returns `Err(())` without mutation when the generation is exhausted.
    #[allow(
        clippy::result_unit_err,
        reason = "generation exhaustion is the sole refusal and retains the current stamp"
    )]
    pub fn advance(&self) -> Result<(), ()> {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                value.checked_add(1)
            })
            .map(|_| ())
            .map_err(|_| ())
    }

    pub(crate) fn same_service(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Exact VM provenance and the generation observed by one local token.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct SeqTraceGenerationStamp {
    service: SeqTraceResetGeneration,
    observed: u64,
}

impl SeqTraceGenerationStamp {
    /// Whether the exact VM still admits this token generation.
    #[must_use]
    pub fn is_current(&self) -> bool {
        self.service.0.load(Ordering::Acquire) == self.observed
    }

    pub(crate) fn same_generation(&self, other: &Self) -> bool {
        self.observed == other.observed && self.service.same_service(&other.service)
    }

    pub(crate) fn belongs_to(&self, service: &SeqTraceResetGeneration) -> bool {
        self.service.same_service(service)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admitted_dist_spawn_header_and_reply_share_destination_reset() {
        let service = SeqTraceResetGeneration::new();
        let mut arguments = crate::ResidentSeqTraceMetadata::new_unadmitted(
            7, 43, true, true, false, false, false, false, None,
        );
        arguments.admit_destination(&service);
        let header = arguments.selected_dist_spawn_header();
        let reply = header.selected_spawn_reply(dreamvm_resources::SeqTraceSender::Node(
            erly_symbols::Atom::known("receiver@host"),
        ));
        let reply = reply.with_owned_label(dreamvm_term::OwnedTerm::portable_atom(
            erly_symbols::Atom::known("label"),
        ));
        assert!(arguments.is_current());
        assert!(header.is_current());
        assert!(reply.is_current());
        service.advance().expect("the original VM reset admits");
        assert!(!arguments.is_current());
        assert!(!header.is_current());
        assert!(!reply.is_current());
        assert_eq!(arguments.selected_serial_pair(), (7, 43));
        assert_eq!(header.selected_serial_pair(), (7, 42));
        let (_, _, serial, sender, previous) = reply.into_wire_parts(
            dreamvm_term::VmIdentityDomain::new()
                .mint_pid(1, 0)
                .expect("one local fallback identity"),
        );
        assert_eq!((previous, serial), (42, 43));
        assert!(matches!(sender, dreamvm_resources::SeqTraceSender::Node(_)));
    }

    #[test]
    fn exhausted_generation_preserves_the_current_stamp() {
        let service = SeqTraceResetGeneration(Arc::new(AtomicU64::new(u64::MAX)));
        let stamp = service.stamp();
        assert!(service.advance().is_err());
        assert!(stamp.is_current());
    }
}
