//! Exact heap and yielding-holder join for retained encode traversal.

#![forbid(unsafe_code)]

use super::*;
use core::num::NonZeroU64;

/// Weak publication claim held by the original resident yielding wrapper.
///
/// This owns no heap and has no releasing destructor. The scheduler retires
/// raw traversal state before explicitly releasing it through the actual heap.
#[doc(hidden)]
pub struct ProcessHeapEncodeFence {
    serial: NonZeroU64,
    publication: RegionRootScanIdentity,
}

/// Refusal to join an encode continuation to its actual unmoved heap.
#[derive(Debug)]
#[doc(hidden)]
pub enum ProcessHeapEncodeFenceFailure {
    TermDomain(TermDomainClockRejection),
    AlreadyFenced,
    ClaimMismatch,
}

impl ProcessTermScope<'_> {
    /// Whether retained raw encode frames exclude heap mutation.
    #[doc(hidden)]
    #[must_use]
    pub fn is_encode_fenced(&self) -> bool {
        self.policy.encode_fence.is_some()
    }

    /// Observe the actual publication for functional fenced-traversal tests.
    ///
    /// This weak identity grants no projection or mutation authority.
    ///
    /// # Errors
    /// Rejects a lease that does not qualify this heap's actual owner.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_encode_publication(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<RegionRootScanIdentity, TermDomainClockRejection> {
        self.region.owner().root_scan_identity(lease)
    }

    /// Arm movement exclusion after useful encode work retains raw frames.
    ///
    /// The caller installs the returned claim in its existing yielding holder
    /// before relinquishing its exclusive resident and heap borrows.
    ///
    /// # Errors
    /// Rejects an invalid lease or an already claimed heap without mutation.
    #[doc(hidden)]
    pub fn arm_encode_fence(
        &mut self,
        lease: &SchedulerTermLease,
        serial: NonZeroU64,
    ) -> Result<ProcessHeapEncodeFence, ProcessHeapEncodeFenceFailure> {
        let publication = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessHeapEncodeFenceFailure::TermDomain)?;
        if self.policy.encode_fence.is_some() {
            return Err(ProcessHeapEncodeFenceFailure::AlreadyFenced);
        }
        self.policy.encode_fence = Some(serial);
        Ok(ProcessHeapEncodeFence {
            serial,
            publication,
        })
    }

    /// Rejoin the original holder and actual heap under the current lease.
    ///
    /// # Errors
    /// Rejects a different publication, holder generation, or invalid lease.
    #[doc(hidden)]
    pub fn validate_encode_fence(
        &self,
        lease: &SchedulerTermLease,
        serial: NonZeroU64,
        claim: &ProcessHeapEncodeFence,
    ) -> Result<(), ProcessHeapEncodeFenceFailure> {
        let publication = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessHeapEncodeFenceFailure::TermDomain)?;
        if self.policy.encode_fence != Some(serial)
            || claim.serial != serial
            || !claim.publication.same_publication(&publication)
        {
            return Err(ProcessHeapEncodeFenceFailure::ClaimMismatch);
        }
        Ok(())
    }

    /// Release only after raw frames and lexical encode reads have retired.
    ///
    /// # Errors
    /// A refused join leaves both the heap fence and holder claim unchanged.
    #[doc(hidden)]
    pub fn release_encode_fence(
        &mut self,
        lease: &SchedulerTermLease,
        serial: NonZeroU64,
        claim: &ProcessHeapEncodeFence,
    ) -> Result<(), ProcessHeapEncodeFenceFailure> {
        self.validate_encode_fence(lease, serial, claim)?;
        self.policy.encode_fence = None;
        Ok(())
    }
}

impl ProcessHeap {
    /// Whether retained raw encode frames exclude collection and imports.
    #[doc(hidden)]
    #[must_use]
    pub fn is_encode_fenced(&self) -> bool {
        self.policy.encode_fence.is_some()
    }
}
