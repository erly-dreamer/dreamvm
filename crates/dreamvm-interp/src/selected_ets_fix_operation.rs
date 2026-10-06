//! Canonical fixation preparation and postlease source retirement.
use super::*;
use dreamvm_ets::ResidentEtsFixationRejection as Rejection;

impl<P: SchedulingPolicy> ProcessImpl<P> {
    /// Withdraw only immutable stage sources into the operation's admitted seat.
    pub(super) fn withdraw_ets_stage_source(&mut self) {
        let holder = self.resident_ets.as_mut().expect("admitted ETS holder");
        let stage = core::mem::replace(&mut holder.stage, ResidentEtsStage::Badarg);
        let retirement = self.pending_ets_clear_retirement.get_or_insert_with(|| {
            ResidentEtsClearRetirementOwner::fill(
                &mut holder.retirement_token,
                ResidentEtsClearRetirementState {
                    cancellation: None,
                    next: None,
                    pagination: None,
                    receipt: None,
                    displaced: None,
                    point: None,
                    counter_source: None,
                    select_step: None,
                    select_publication: None,
                    owner_transfer: None,
                    transfer_publisher: None,
                },
            )
        });
        assert!(
            retirement.counter_source.is_none(),
            "previous slice retires before another withdrawal"
        );
        retirement.counter_source = Some(ResidentEtsCounterSourceRetirement {
            match_compile: None,
            match_program: None,
            match_candidate: None,
            match_retirement: None,
            element_plan: None,
            stage: Some(stage),
            input: None,
            recipe: None,
            plan: None,
            prepared_plan: None,
            decoded_values: None,
            original_integers: None,
        });
    }

    /// Advance at most one reduction-bounded fixation preparation slice.
    ///
    /// # Errors
    /// Retains exact source ownership on scratch refusal or stale revision.
    #[doc(hidden)]
    pub fn advance_ets_fixation(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        if self.fcalls <= 0 {
            return Ok(());
        }
        let budget = usize::try_from(self.fcalls).unwrap_or(usize::MAX).min(64);
        self.fcalls = self.fcalls.saturating_sub(budget as i32);
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::FixationBuild { receipt, ready, .. } = &mut holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        match holder.registry.advance_fixation(receipt, budget) {
            Ok(done) => {
                *ready = done;
                Ok(())
            }
            Err(Rejection::Allocation) => Err(ResidentEtsFailure::Allocation),
            Err(Rejection::Stale) => {
                let retry = receipt.retry_request();
                self.withdraw_ets_stage_source();
                self.resident_ets.as_mut().expect("admitted holder").stage =
                    ResidentEtsStage::FixationBuild {
                        receipt: retry,
                        displaced: None,
                        ready: false,
                    };
                Ok(())
            }
            Err(Rejection::SystemLimit) => {
                self.withdraw_ets_stage_source();
                self.resident_ets.as_mut().expect("admitted holder").stage =
                    ResidentEtsStage::SystemLimit;
                Ok(())
            }
            Err(_) => Err(ResidentEtsFailure::Table),
        }
    }

    pub(super) fn commit_ets_fixation(
        &mut self,
        request: &ResidentEtsRequest,
        result: ProcessWord,
        time: dreamvm_ets::ResidentEtsFixationTime,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::FixationBuild {
            receipt,
            displaced,
            ready: true,
        } = &mut holder.stage
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        match holder.registry.commit_fixation(receipt, time) {
            Ok(old) => {
                *displaced = old;
                self.withdraw_ets_stage_source();
                self.finish_ets_result_validated(result);
            }
            Err(Rejection::Stale) => {
                let retry = receipt.retry_request();
                self.withdraw_ets_stage_source();
                self.resident_ets.as_mut().expect("admitted holder").stage =
                    ResidentEtsStage::FixationBuild {
                        receipt: retry,
                        displaced: None,
                        ready: false,
                    };
            }
            Err(failure @ (Rejection::Badarg | Rejection::SystemLimit)) => {
                self.withdraw_ets_stage_source();
                self.resident_ets.as_mut().expect("admitted holder").stage =
                    if failure == Rejection::SystemLimit {
                        ResidentEtsStage::SystemLimit
                    } else {
                        ResidentEtsStage::Badarg
                    };
            }
            Err(Rejection::Allocation) => return Err(ResidentEtsFailure::Allocation),
            Err(_) => return Err(ResidentEtsFailure::Table),
        }
        Ok(())
    }
}
