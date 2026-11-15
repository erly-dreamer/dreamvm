//! Bounded fixation-info observation and per-process result construction.
use super::*;

pub(super) enum InfoPhase {
    Scan,
    Build { next: usize },
    Finish,
}

fn rejection(reason: dreamvm_ets::ResidentEtsFixationRejection) -> ResidentEtsFailure {
    match reason {
        dreamvm_ets::ResidentEtsFixationRejection::Allocation => ResidentEtsFailure::Allocation,
        dreamvm_ets::ResidentEtsFixationRejection::SystemLimit => ResidentEtsFailure::Table,
        dreamvm_ets::ResidentEtsFixationRejection::Badarg => ResidentEtsFailure::Badarg,
        _ => ResidentEtsFailure::Table,
    }
}

impl ProcessImpl {
    /// Admit the bounded fixation observation before copying process roles.
    /// Refusal retains the original table and instruction request.
    ///
    /// # Errors
    /// Returns exact-request or observation-admission refusal.
    #[doc(hidden)]
    pub fn begin_ets_info_fixation(
        &mut self,
        request: &ResidentEtsRequest,
        tail: ProcessWord,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated info holder");
        let ResidentEtsStage::InfoFixationStart { table, monotonic } = &*holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        let observation = table.prepare_fixation_observation().map_err(rejection)?;
        let monotonic = *monotonic;
        let phase = observation
            .snapshot()
            .map_or(InfoPhase::Scan, |snapshot| InfoPhase::Build {
                next: snapshot.processes.len(),
            });
        holder.result_root = Some(tail);
        *holder.stage = ResidentEtsStage::InfoFixation {
            observation,
            monotonic,
            phase,
            plan: None,
        };
        Ok(())
    }

    /// Copy one qualified per-process count, or replace a stale observation.
    /// The superseded owner retires through the existing postlease receipt.
    ///
    /// # Errors
    /// Returns typed refusal without consuming the current observation.
    #[doc(hidden)]
    pub fn advance_ets_info_fixation(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<usize, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated info holder");
        let ResidentEtsStage::InfoFixation {
            observation,
            monotonic,
            phase: InfoPhase::Scan,
            ..
        } = &mut *holder.stage
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        match observation.advance(1) {
            Ok(complete) => {
                if complete {
                    let length = observation
                        .snapshot()
                        .expect("completed observation")
                        .processes
                        .len();
                    if let ResidentEtsStage::InfoFixation { phase, .. } = &mut *holder.stage {
                        *phase = InfoPhase::Build { next: length };
                    }
                }
                Ok(1)
            }
            Err(dreamvm_ets::ResidentEtsFixationRejection::Stale) => {
                let successor = observation.retry().map_err(rejection)?;
                let monotonic = *monotonic;
                let phase =
                    successor
                        .snapshot()
                        .map_or(InfoPhase::Scan, |snapshot| InfoPhase::Build {
                            next: snapshot.processes.len(),
                        });
                self.withdraw_ets_stage_source();
                *self
                    .resident_ets
                    .as_mut()
                    .expect("retained info holder")
                    .stage = ResidentEtsStage::InfoFixation {
                    observation: successor,
                    monotonic,
                    phase,
                    plan: None,
                };
                Ok(1)
            }
            Err(reason) => Err(rejection(reason)),
        }
    }

    /// Borrow the inventoried tail and move one replayable immutable build plan.
    /// Each plan builds one PID/count cell or the final clock/list tuple.
    ///
    /// # Errors
    /// Returns exact-request or plan-admission refusal.
    #[doc(hidden)]
    pub fn take_ets_info_fixation_build(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(ProcessWord, PreparedTermBuildPlan), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated info holder");
        let tail = holder.result_root.ok_or(ResidentEtsFailure::StaleRequest)?;
        let ResidentEtsStage::InfoFixation {
            observation,
            monotonic,
            phase: InfoPhase::Build { next },
            plan,
        } = &mut *holder.stage
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        if plan.is_none() {
            let snapshot = observation
                .snapshot()
                .ok_or(ResidentEtsFailure::StaleRequest)?;
            let entry = if *next == 0 {
                None
            } else {
                Some(
                    snapshot
                        .processes
                        .get(*next - 1)
                        .ok_or(ResidentEtsFailure::StaleRequest)?
                        .clone(),
                )
            };
            let time = snapshot.time;
            let monotonic = *monotonic;
            *plan = Some(
                PreparedTermBuildPlan::build(1, move |builder, roots| {
                    let tail = builder.existing(
                        roots
                            .get(0)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let result = if let Some((pid, count)) = entry {
                        let pid = builder.pid(pid)?;
                        let count = builder.unsigned_integer(count)?;
                        let entry = builder.tuple(&[pid, count])?;
                        builder.cons(entry, tail)?
                    } else if let Some(time) = time {
                        let time = if monotonic {
                            builder.signed_integer(time.monotonic)?
                        } else {
                            let mega = builder.unsigned_integer(time.timestamp[0])?;
                            let sec = builder.unsigned_integer(time.timestamp[1])?;
                            let micro = builder.unsigned_integer(time.timestamp[2])?;
                            builder.tuple(&[mega, sec, micro])?
                        };
                        builder.tuple(&[time, tail])?
                    } else {
                        builder.atom(erly_symbols::Atom::known("false"))?
                    };
                    builder.select_result(result)
                })
                .map_err(|reason| {
                    if matches!(reason, RegionSetTermBuildRejection::Allocation) {
                        ResidentEtsFailure::Allocation
                    } else {
                        ResidentEtsFailure::Projection
                    }
                })?,
            );
        }
        Ok((tail, plan.take().ok_or(ResidentEtsFailure::StaleRequest)?))
    }

    /// Commit one complete cell without advancing on refused publication.
    ///
    /// # Errors
    /// Returns exact-request or phase refusal.
    #[doc(hidden)]
    pub fn finish_ets_info_fixation_item(
        &mut self,
        request: &ResidentEtsRequest,
        result: ProcessWord,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated info holder");
        let ResidentEtsStage::InfoFixation { phase, plan, .. } = &mut *holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        let InfoPhase::Build { next } = phase else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        if plan.is_some() {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        if *next == 0 {
            *phase = InfoPhase::Finish;
        } else {
            *next -= 1;
        }
        holder.result_root = Some(result);
        Ok(())
    }

    /// Publish the completed tuple and retire its frozen observation postlease.
    ///
    /// # Errors
    /// Returns exact-request or unfinished-result refusal.
    #[doc(hidden)]
    pub fn finish_ets_info_fixation(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_ref().expect("validated info holder");
        if !matches!(
            *holder.stage,
            ResidentEtsStage::InfoFixation {
                phase: InfoPhase::Finish,
                plan: None,
                ..
            }
        ) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let result = holder.result_root.ok_or(ResidentEtsFailure::StaleRequest)?;
        self.withdraw_ets_stage_source();
        self.finish_ets_result(request, result)
    }
}
