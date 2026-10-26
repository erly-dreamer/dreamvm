//! Canonical TRACE continuation destination for the original message bank.

use dreamvm_error::{
    YieldingBuildTarget, YieldingEquality, YieldingListCell, YieldingMapSnapshotId,
    YieldingMapSnapshotStep, YieldingResumeDestination, YieldingResumeFailure as Failure,
    YieldingRootId, YieldingSemanticPurpose, YieldingSemanticResult, YieldingSemanticStep,
};
use dreamvm_process::selected_message_trace_roots::SelectedMessageTraceRoots;
use dreamvm_term::{OwnedTerm, PreparedTermBuildPlan, SchedulerTermLease};

pub(crate) struct MessageTracePrimitiveDestination<'a, 'heap> {
    pub(crate) bank: &'a mut SelectedMessageTraceRoots,
    pub(crate) scope: &'a mut dreamvm_gc::ProcessTermScope<'heap>,
    pub(crate) lease: &'a SchedulerTermLease,
    pub(crate) atoms: &'a dreamvm_atom_table::AtomTable,
    pub(crate) arguments: &'a [OwnedTerm],
    pub(crate) seed_arguments: &'a [(YieldingRootId, usize)],
    pub(crate) terminal: &'a mut Option<Result<OwnedTerm, ()>>,
    pub(crate) observed_work: &'a mut usize,
    pub(crate) allocation_retry: &'a mut bool,
    pub(crate) trace_action: &'a mut super::selected_message_trace::MessageTraceAction,
    pub(crate) retirement:
        &'a mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
}

impl MessageTracePrimitiveDestination<'_, '_> {
    fn roots(
        &mut self,
    ) -> Result<&mut dreamvm_process::yielding_roots::ResidentYieldingRootSlab, Failure> {
        self.bank.yielding.as_mut().ok_or(Failure::InvalidRoot)
    }

    fn complete(&mut self, value: Result<OwnedTerm, ()>) -> Result<(), Failure> {
        if self.terminal.is_some() {
            return Err(Failure::BackendInvariant);
        }
        *self.terminal = Some(value);
        Ok(())
    }
}

impl YieldingResumeDestination for MessageTracePrimitiveDestination<'_, '_> {
    fn admit_trace_transaction(
        &mut self,
    ) -> Result<dreamvm_error::YieldingTracerModuleQualification, Failure> {
        use super::selected_message_trace::MessageTraceAdmission as Admission;
        use dreamvm_error::YieldingTracerModuleQualification as Answer;
        match &self.trace_action.admission {
            Some(Admission::Ready(_)) => Ok(Answer::Qualified),
            Some(Admission::Rejected) => Ok(Answer::Rejected),
            Some(Admission::Needed(_)) => Ok(Answer::Pending),
            None => {
                self.trace_action.admission = Some(Admission::Needed(None));
                Ok(Answer::Pending)
            }
        }
    }

    fn qualify_tracer_module(
        &mut self,
        module: &erly_symbols::Atom,
    ) -> Result<dreamvm_error::YieldingTracerModuleQualification, Failure> {
        use super::selected_message_trace::{
            MessageTraceAdmission as Admission, MessageTraceQualification as Qualification,
        };
        use dreamvm_error::YieldingTracerModuleQualification as Answer;
        if matches!(&self.trace_action.qualification, Some(Qualification::Rejected(rejected)) if rejected == module)
        {
            return Ok(Answer::Rejected);
        }
        let Some(Admission::Ready(admission)) = &self.trace_action.admission else {
            return Err(Failure::BackendInvariant);
        };
        if (module.as_str() == "erl_tracer" && admission.module().is_none())
            || admission.module() == Some(module)
        {
            return Ok(Answer::Qualified);
        }
        self.trace_action.qualification = Some(Qualification::Requested(module.clone()));
        Ok(Answer::Pending)
    }

    fn settle_trace4(
        &mut self,
        request: &dreamvm_error::YieldingTrace4Request,
    ) -> Result<dreamvm_error::YieldingTrace4Settlement, Failure> {
        use super::selected_message_trace::MessageTraceChange as Change;
        use dreamvm_error::{YieldingTrace4Purpose, YieldingTrace4Settlement as Settlement};
        if !matches!(request.purpose, YieldingTrace4Purpose::MatchAction { .. }) {
            return Err(Failure::BackendInvariant);
        }
        match self.trace_action.change.as_ref() {
            None => {
                self.trace_action.change = Some(Change::Requested {
                    request: request.clone(),
                });
                Ok(Settlement::Pending)
            }
            Some(Change::Ready(result)) => {
                let result = *result;
                self.trace_action.change = None;
                match result {
                    Ok(value) => {
                        self.complete(Ok(OwnedTerm::portable_atom(erly_symbols::Atom::known(
                            if value { "true" } else { "false" },
                        ))))?;
                        Ok(Settlement::Returned)
                    }
                    Err(()) => {
                        self.complete(Err(()))?;
                        Ok(Settlement::Raised)
                    }
                }
            }
            Some(Change::Requested { .. } | Change::Waiting { .. }) => Ok(Settlement::Pending),
        }
    }

    fn pop_list_root(&mut self, source: YieldingRootId) -> Result<YieldingListCell, Failure> {
        self.bank
            .yielding
            .as_mut()
            .ok_or(Failure::InvalidRoot)?
            .pop_list_root(self.scope, source)
    }

    fn tuple_arity(&mut self, root: YieldingRootId) -> Result<Option<usize>, Failure> {
        self.bank
            .yielding
            .as_ref()
            .ok_or(Failure::InvalidRoot)?
            .tuple_arity(self.scope, root)
    }

    fn retain_tuple_element(
        &mut self,
        root: YieldingRootId,
        index: usize,
    ) -> Result<YieldingRootId, Failure> {
        let slab = self.bank.yielding.as_mut().ok_or(Failure::InvalidRoot)?;
        let target = slab.retain(root)?;
        let projected = {
            let (source, target) = slab.slots_mut(root, target)?;
            self.scope
                .project_tuple_element_into(*source, index, target)
        };
        if matches!(projected, Ok(true)) {
            Ok(target)
        } else {
            slab.release(target)?;
            Err(Failure::Projection)
        }
    }

    fn retain_root(&mut self, root: YieldingRootId) -> Result<YieldingRootId, Failure> {
        self.roots()?.retain(root)
    }

    fn release_root(&mut self, root: YieldingRootId) -> Result<(), Failure> {
        self.roots()?.release(root)
    }

    fn roots_equal(
        &mut self,
        _: YieldingRootId,
        _: YieldingRootId,
        _: YieldingEquality,
    ) -> Result<bool, Failure> {
        // The canonical TRACE comparison continuation uses its bounded pair.
        Err(Failure::BackendInvariant)
    }

    fn advance_semantic_pair(
        &mut self,
        left: YieldingRootId,
        right: YieldingRootId,
        purpose: YieldingSemanticPurpose,
        budget: u32,
    ) -> Result<YieldingSemanticStep, Failure> {
        use dreamvm_term::PreparedMapUpdateCandidateSemanticProgress as Progress;
        let terms = dreamvm_process::ProcessTermContext::new(self.scope);
        let step = terms
            .with_yielding_semantic_pair_loan(|loan| {
                self.bank.semantic_pair.advance_resident_comparison(
                    self.bank.yielding.as_mut().ok_or(Failure::InvalidRoot)?,
                    loan,
                    self.lease,
                    left,
                    right,
                    purpose,
                    budget.max(1) as usize,
                    |_| true,
                )
            })
            .map_err(|_| Failure::Projection)?;
        let reductions = u32::try_from(step.work).unwrap_or(u32::MAX);
        *self.observed_work = self.observed_work.saturating_add(step.work);
        let pending = || {
            Ok(YieldingSemanticStep::Pending {
                reductions: reductions.max(1),
            })
        };
        let pair = &mut self.bank.semantic_pair;
        let reserve = match step.progress {
            Progress::Pending { .. } => return pending(),
            Progress::NeedPairCapacity { .. } => pair.semantics.try_reserve_pending_pair_capacity(),
            Progress::NeedBindingCapacity { .. } => {
                pair.semantics.try_reserve_pending_binding_capacity()
            }
            Progress::NeedResidentIdentityCapacity { .. } => pair
                .semantics
                .try_reserve_pending_resident_identity_capacity(),
            Progress::NeedHybridScheduleCapacity { .. } => pair
                .semantics
                .try_reserve_pending_hybrid_schedule_capacity(),
            Progress::RetireDuplicateResidentRoot {
                duplicate_role,
                canonical_role,
                ..
            } => {
                let expected = pair
                    .semantic_roots
                    .len()
                    .checked_add(1)
                    .ok_or(Failure::InvalidRoot)?;
                if duplicate_role != expected
                    || duplicate_role < 2
                    || canonical_role >= duplicate_role
                    || pair.semantic_root_admission.is_some()
                {
                    return Err(Failure::InvalidRoot);
                }
                pair.semantic_roots.pop();
                return pending();
            }
            Progress::Ready { equal, .. }
                if matches!(purpose, YieldingSemanticPurpose::ExactEquality) =>
            {
                pair.clear();
                return Ok(YieldingSemanticStep::Ready {
                    result: YieldingSemanticResult::Equality(equal),
                    reductions,
                });
            }
            Progress::ReadyOrder { order, .. }
                if matches!(
                    purpose,
                    YieldingSemanticPurpose::ArithmeticOrder | YieldingSemanticPurpose::TotalOrder
                ) =>
            {
                pair.clear();
                return Ok(YieldingSemanticStep::Ready {
                    result: YieldingSemanticResult::Ordering(order),
                    reductions,
                });
            }
            _ => return Err(Failure::BackendInvariant),
        };
        match reserve {
            Ok(()) => pending(),
            Err(dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                *self.allocation_retry = true;
                pending()
            }
            Err(_) => Err(Failure::Projection),
        }
    }

    fn root_hash(&mut self, _: YieldingRootId) -> Result<u64, Failure> {
        Err(Failure::BackendInvariant)
    }

    fn binary_len(&mut self, root: YieldingRootId) -> Result<Option<usize>, Failure> {
        self.bank
            .yielding
            .as_ref()
            .ok_or(Failure::InvalidRoot)?
            .binary_len(self.scope, root)
    }

    fn copy_binary_window(
        &mut self,
        _: YieldingRootId,
        _: usize,
        _: &mut [u8],
    ) -> Result<bool, Failure> {
        Err(Failure::BackendInvariant)
    }

    fn etf_identity(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_error::YieldingEtfIdentity>, Failure> {
        let word = self.roots()?.word(root)?;
        self.scope
            .with_term_ref(word, |term| {
                if let Some(port) = term.as_port()? {
                    return Ok(Some(dreamvm_error::YieldingEtfIdentity::Port(port)));
                }
                Ok(term
                    .with_pid(Clone::clone)?
                    .map(dreamvm_error::YieldingEtfIdentity::Pid))
            })
            .map_err(|_| Failure::Projection)?
            .map_err(|_: dreamvm_term::RegionSetTermProjectionRejection| Failure::Projection)
    }

    fn take_owned_roots(&mut self, roots: &[YieldingRootId]) -> Result<Vec<OwnedTerm>, Failure> {
        let mut words = Vec::new();
        words
            .try_reserve_exact(roots.len())
            .map_err(|_| Failure::Allocation)?;
        for root in roots {
            words.push(self.roots()?.word(*root)?);
        }
        // Detach under the original bank and scope, releasing its slab seats
        // only after the complete immutable cohort exists.
        let owned = self
            .scope
            .detach_owned_term_cohort(self.lease, &words, self.retirement)
            .result
            .map_err(|_| Failure::Build)?
            .into_exact_terms();
        if owned.len() != roots.len() {
            return Err(Failure::BackendInvariant);
        }
        for root in roots {
            self.roots()?.release(*root)?;
        }
        Ok(owned)
    }

    fn atom_identity(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<erly_symbols::Atom>, Failure> {
        let word = self.roots()?.word(root)?;
        self.scope
            .with_term_ref(word, |term| term.as_atom())
            .map_err(|_| Failure::Projection)?
            .map_err(|_| Failure::Projection)
    }

    fn small_integer(&mut self, root: YieldingRootId) -> Result<Option<i64>, Failure> {
        let word = self.roots()?.word(root)?;
        self.scope
            .with_term_ref(word, |term| term.as_small())
            .map_err(|_| Failure::Projection)
    }

    fn install_map_snapshot_step(
        &mut self,
        _: YieldingMapSnapshotId,
        _: YieldingRootId,
    ) -> Result<YieldingMapSnapshotStep, Failure> {
        Err(Failure::BackendInvariant)
    }

    fn install_term_plan(
        &mut self,
        plan: PreparedTermBuildPlan,
        roots: &[YieldingRootId],
        target: YieldingBuildTarget,
    ) -> Result<(), Failure> {
        // The catalog's canonical length and comparison continuations produce
        // scalar plans. Min/max return their actual admitted argument instead.
        if !roots.is_empty() || !matches!(target, YieldingBuildTarget::Return) {
            return Err(Failure::BackendInvariant);
        }
        match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
            self.lease,
            Vec::new(),
            plan,
            |atom: erly_symbols::Atom| self.atoms.intern(atom.as_str()),
        ) {
            Ok((value, false)) => self.complete(Ok(value)),
            Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
                assert!(
                    owned.is_empty(),
                    "a scalar continuation has no owned inputs"
                );
                drop(plan);
                Err(Failure::RootInventory)
            }
            _ => Err(Failure::Build),
        }
    }

    fn install_return_root(&mut self, root: YieldingRootId) -> Result<(), Failure> {
        self.roots()?.validate(root)?;
        let index = self
            .seed_arguments
            .iter()
            .find_map(|(seed, index)| (*seed == root).then_some(*index))
            .ok_or(Failure::InvalidRoot)?;
        let value = self
            .arguments
            .get(index)
            .ok_or(Failure::InvalidRoot)?
            .clone();
        self.complete(Ok(value))
    }

    fn install_badarg(&mut self) -> Result<(), Failure> {
        self.complete(Err(()))
    }

    fn install_length_badarg(&mut self, original: YieldingRootId) -> Result<(), Failure> {
        self.roots()?.validate(original)?;
        self.complete(Err(()))
    }
}
