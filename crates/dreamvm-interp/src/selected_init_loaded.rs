//! Fetch and clear the exact boot-loaded cohort through one result transaction.
use super::*;
use dreamvm_code_server::{BootLoadedClaim, BootLoadedRejection, CodeServer};

pub(super) struct FetchLoaded {
    server: Arc<Mutex<CodeServer>>,
    claim: Mutex<Option<BootLoadedClaim>>,
}

pub(super) enum Failure {
    Retry,
    SystemLimit,
    Invariant,
}

impl FetchLoaded {
    pub(super) fn new(server: Arc<Mutex<CodeServer>>) -> Self {
        Self {
            server,
            claim: Mutex::new(None),
        }
    }

    pub(super) fn prepare_plan(&self) -> Result<PreparedTermBuildPlan, Failure> {
        let mut retained = self
            .claim
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if retained.is_none() {
            let claim = self
                .server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .claim_boot_loaded()
                .map_err(|failure| match failure {
                    BootLoadedRejection::Busy | BootLoadedRejection::Allocation => Failure::Retry,
                    BootLoadedRejection::GenerationExhausted => Failure::SystemLimit,
                    BootLoadedRejection::Invariant => Failure::Invariant,
                })?;
            *retained = Some(claim);
        }
        let claim = retained.as_ref().expect("one retained cohort claim");
        // Notifications are stored in arrival order, while OTP prepends each
        // notification to State.loaded. Build backwards from that result order.
        PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let mut list = builder.nil()?;
            for entry in claim.entries().rev() {
                let name = builder.atom(entry.module.clone())?;
                let filename =
                    build_compatibility_charlist(builder, &entry.filename.to_string_lossy())?;
                let record = builder.tuple(&[name, filename])?;
                list = builder.cons(record, list)?;
            }
            builder.select_result(list)
        })
        .map_err(|failure| match failure {
            RegionSetTermBuildRejection::Allocation => Failure::Retry,
            RegionSetTermBuildRejection::Capacity => Failure::SystemLimit,
            _ => Failure::Invariant,
        })
    }

    pub(super) fn commit(&self) {
        let claim = self
            .claim
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("successful fetch retained one exact claim");
        self.server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .commit_boot_loaded_claim(claim)
            .expect("the terminal owns the exact boot-loaded prefix");
    }
}

impl Drop for FetchLoaded {
    fn drop(&mut self) {
        if let Some(claim) = self
            .claim
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            self.server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .cancel_boot_loaded_claim(claim)
                .expect("cancellation retains the exact boot-loaded cohort");
        }
    }
}

impl<P: SchedulingPolicy> ProcessImpl<P> {
    /// Whether this exact request owns the bootstrap cohort result transaction.
    ///
    /// # Errors
    /// Returns a stale-request refusal if the retained holder is absent or its
    /// generation, resume position, or dispatch owner differs from the request.
    pub fn resident_init_fetch_loaded(
        &self,
        request: &ResidentStatelessBifRequest,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif()
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || !holder.owner.same_dispatch_owner(&request.owner)
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        Ok(self
            .gates
            .resident_stateless_bif()
            .as_ref()
            .is_some_and(|holder| {
                matches!(
                    holder.compatibility_build.as_ref(),
                    Some(ResidentCompatibilityBuildAnswer::FetchLoaded(_))
                )
            }))
    }
}
