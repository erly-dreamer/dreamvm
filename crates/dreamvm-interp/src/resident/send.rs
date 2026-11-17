//! Resident send settlement.

use crate::*;

/// Same-IP holder for one selected process send and its bounded detach.
pub(crate) struct SelectedSendHolderInner {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) site: SelectedSendSite,
    pub(crate) target: SelectedSendTarget,
    pub(crate) routes: Vec<dreamvm_trace::registry::SelectedMessageTraceRoute>,
    pub(crate) detach: Option<dreamvm_process::ResidentSendSourceDetachSession>,
    pub(crate) owned_send_preparation: Option<dreamvm_gc::ProcessSelectedOwnedSendPreparation>,
    pub(crate) badarg_prepared: bool,
    pub(crate) copy_settled: bool,
    pub(crate) copy_acceptance: Option<dreamvm_process::PreparedResidentSendCopyAcceptance>,
    pub(crate) copy_token_accepted: bool,
    pub(crate) saved_call_recorded: bool,
    pub(crate) copy_retirement: Vec<(
        dreamvm_process::PreparedResidentSignalDelivery,
        Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>,
    )>,
    pub(crate) policy: SelectedSendPolicy,
}

crate::resident_owner_transfer::cold_custody_box! {
    pub(crate) struct SelectedSendHolder(pub(crate) SelectedSendHolderInner);
}

/// The one selected-send authority owned by the interpreter.
///
/// `Options` and `Ready` are mutually exclusive. Finishing the bounded list
/// scan replaces the former with the latter in one lexical callback before
/// target classification can become visible to the scheduler.
// The admitted send holder carries its detach rollback state without a second allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum SelectedSendState {
    Options(SelectedSendOptionsOwner),
    Ready(SelectedSendHolder),
}

impl SelectedSendState {
    pub(crate) fn ready(&self) -> Option<&SelectedSendHolder> {
        match self {
            Self::Ready(holder) => Some(holder),
            Self::Options(_) => None,
        }
    }

    fn ready_mut(&mut self) -> Option<&mut SelectedSendHolder> {
        match self {
            Self::Ready(holder) => Some(holder),
            Self::Options(_) => None,
        }
    }
}

pub(crate) struct SelectedSendOptionsHolder {
    pub(crate) resume_ip: usize,
    pub(crate) site: SelectedSendSite,
    pub(crate) cursor: ExecutionWord,
    pub(crate) policy: SelectedSendPolicy,
}

crate::resident_owner_transfer::cold_plain_box! {
    pub(crate) struct SelectedSendOptionsOwner(pub(crate) SelectedSendOptionsHolder);
}

pub(crate) enum SelectedSendOptionsStep {
    Pending,
    Ready(SelectedSendPolicy),
    Badopt,
}

/// Rootless lexical continuation for one selected send transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectedSendSite {
    /// The dedicated BEAM `send` instruction returns its message and advances.
    Opcode,
    /// A send or callable bang intercept preserves the authored external call.
    External {
        function: &'static str,
        diagnostic_site: &'static str,
        tail: bool,
        return_role: SelectedSendReturnRole,
        arity: u8,
    },
}

/// Rootless result selected before one selected send becomes visible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectedSendReturnRole {
    Message,
    Ok,
}

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
    pub(crate) fn validate_selected_send_request(
        &self,
        request: &SelectedSendRequest,
    ) -> Result<&SelectedSendHolder, SelectedSendFailure> {
        let holder = self
            .selected_send
            .as_ref()
            .and_then(SelectedSendState::ready)
            .ok_or(SelectedSendFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.resume_ip != self.ip
        {
            return Err(SelectedSendFailure::StaleRequest);
        }
        Ok(holder)
    }

    /// Snapshot the unchanged send target and ordinary trace routes.
    #[doc(hidden)]
    pub fn selected_send_snapshot(
        &self,
        request: &SelectedSendRequest,
    ) -> Result<
        (
            SelectedSendTarget,
            Vec<dreamvm_trace::registry::SelectedMessageTraceRoute>,
            SelectedSendPolicy,
        ),
        SelectedSendFailure,
    > {
        let holder = self.validate_selected_send_request(request)?;
        Ok((holder.target.clone(), holder.routes.clone(), holder.policy))
    }

    /// Revalidate the exact retained send request before publication.
    #[doc(hidden)]
    pub fn validate_selected_send(
        &self,
        request: &SelectedSendRequest,
    ) -> Result<(), SelectedSendFailure> {
        self.validate_selected_send_request(request)?;
        Ok(())
    }

    /// Prevalidate every interpreter mutation required after send publication.
    #[doc(hidden)]
    pub fn validate_selected_send_completion(
        &self,
        request: &SelectedSendRequest,
    ) -> Result<(), SelectedSendFailure> {
        let site = self.validate_selected_send_request(request)?.site;
        self.validate_selected_send_site_completion(site)
    }

    pub(crate) fn validate_selected_send_site_completion(
        &self,
        site: SelectedSendSite,
    ) -> Result<(), SelectedSendFailure> {
        self.x_regs
            .get(1)
            .ok_or(SelectedSendFailure::StaleRequest)?;
        match site {
            SelectedSendSite::Opcode | SelectedSendSite::External { tail: false, .. } => {
                self.ip
                    .checked_add(1)
                    .ok_or(SelectedSendFailure::StaleRequest)?;
            }
            SelectedSendSite::External { tail: true, .. } => {
                if self.direct_tail_return_pending || self.direct_tail_return_after_yielding {
                    return Err(SelectedSendFailure::StaleRequest);
                }
            }
        }
        Ok(())
    }

    /// Prepare the exact selected send result before any trace or payload is
    /// published. The returned word is borrowed only until the uninterrupted
    /// completion commit and is never retained by the send holder.
    #[doc(hidden)]
    pub fn prepare_selected_send_completion(
        &self,
        request: &SelectedSendRequest,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        atom_table: &dreamvm_atom_table::AtomTable,
    ) -> Result<ExecutionWord, SelectedSendFailure> {
        let site = self.validate_selected_send_request(request)?.site;
        self.prepare_selected_send_site_completion(site, terms, atom_table)
    }

    pub(crate) fn prepare_selected_send_site_completion(
        &self,
        site: SelectedSendSite,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        atom_table: &dreamvm_atom_table::AtomTable,
    ) -> Result<ExecutionWord, SelectedSendFailure> {
        self.prepare_selected_send_site_completion_with_scope(site, terms, atom_table, None)
    }

    pub(crate) fn prepare_selected_send_site_completion_with_scope(
        &self,
        site: SelectedSendSite,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        atom_table: &dreamvm_atom_table::AtomTable,
        scope: Option<&mut dreamvm_gc::ProcessTermScope<'_>>,
    ) -> Result<ExecutionWord, SelectedSendFailure> {
        let role = match site {
            SelectedSendSite::Opcode => SelectedSendReturnRole::Message,
            SelectedSendSite::External { return_role, .. } => return_role,
        };
        match role {
            SelectedSendReturnRole::Message => self
                .x_regs
                .get(1)
                .copied()
                .ok_or(SelectedSendFailure::StaleRequest),
            SelectedSendReturnRole::Ok => {
                let atom = atom_table
                    .existing("ok")
                    .ok_or(SelectedSendFailure::StaleRequest)?;
                match scope {
                    Some(scope) => scope.atom(&atom),
                    None => terms.atom_word(&atom),
                }
                .map_err(|_| SelectedSendFailure::StaleRequest)
            }
        }
    }

    /// Prepare one options-selected atom result for a send that performs no
    /// trace, sequential-trace, or payload publication.
    #[doc(hidden)]
    pub fn prepare_selected_send_atom_completion(
        &self,
        request: &SelectedSendRequest,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        atom_table: &dreamvm_atom_table::AtomTable,
        name: &str,
    ) -> Result<ExecutionWord, SelectedSendFailure> {
        let holder = self.validate_selected_send_request(request)?;
        if !matches!(holder.site, SelectedSendSite::External { arity: 3, .. }) {
            return Err(SelectedSendFailure::StaleRequest);
        }
        let atom = atom_table
            .existing(name)
            .ok_or(SelectedSendFailure::StaleRequest)?;
        terms
            .atom_word(&atom)
            .map_err(|_| SelectedSendFailure::StaleRequest)
    }

    /// Lend the still-rooted message argument to the scheduler terminal.
    #[doc(hidden)]
    pub fn selected_send_message_word(
        &self,
        request: &SelectedSendRequest,
    ) -> Result<ExecutionWord, SelectedSendFailure> {
        self.validate_selected_send_request(request)?;
        self.x_regs
            .get(1)
            .copied()
            .ok_or(SelectedSendFailure::StaleRequest)
    }

    /// Qualify the original tokenless direct self target without cloning trace routes.
    #[doc(hidden)]
    pub fn selected_send_is_unprioritized_self(
        &self,
        request: &SelectedSendRequest,
        pid: &Pid,
    ) -> Result<bool, SelectedSendFailure> {
        let holder = self.validate_selected_send_request(request)?;
        if holder.policy.priority {
            return Ok(false);
        }
        Ok(match &holder.target {
            SelectedSendTarget::Pid(target) | SelectedSendTarget::Registered { target, .. } => {
                target == pid
            }
            SelectedSendTarget::LocalRegistered {
                target: Some(target),
                ..
            } => target == pid,
            _ => false,
        })
    }

    /// Read the retained alias and priority for the selected copy receipt.
    #[doc(hidden)]
    pub fn selected_send_copy_shape(
        &self,
        request: &SelectedSendRequest,
    ) -> Result<(Option<dreamvm_term::Ref>, bool), SelectedSendFailure> {
        let holder = self.validate_selected_send_request(request)?;
        let alias = match &holder.target {
            SelectedSendTarget::Alias(reference) => Some(reference.clone()),
            _ => None,
        };
        Ok((alias, holder.policy.priority))
    }

    /// Whether one exact selected send targets the local port terminal.
    #[doc(hidden)]
    pub fn selected_send_targets_port(
        &self,
        request: &SelectedSendRequest,
    ) -> Result<bool, SelectedSendFailure> {
        Ok(matches!(
            self.validate_selected_send_request(request)?.target,
            SelectedSendTarget::Port { .. }
        ))
    }

    /// Whether the port source cohort must retain the whole message result.
    #[doc(hidden)]
    pub fn selected_port_send_includes_message_return(
        &self,
        request: &SelectedSendRequest,
    ) -> Result<bool, SelectedSendFailure> {
        let holder = self.validate_selected_send_request(request)?;
        if !matches!(holder.target, SelectedSendTarget::Port { .. }) {
            return Err(SelectedSendFailure::StaleRequest);
        }
        Ok(matches!(
            holder.site,
            SelectedSendSite::Opcode | SelectedSendSite::External { arity: 2, .. }
        ))
    }

    /// Whether the exact port source cohort projects nested command data.
    #[doc(hidden)]
    pub fn selected_port_send_projects_command_data(
        &self,
        request: &SelectedSendRequest,
    ) -> Result<bool, SelectedSendFailure> {
        let holder = self.validate_selected_send_request(request)?;
        let SelectedSendTarget::Port { operation, .. } = &holder.target else {
            return Err(SelectedSendFailure::StaleRequest);
        };
        Ok(matches!(
            operation,
            dreamvm_port::ResidentPortBang::Command { .. }
        ))
    }

    /// Lend the exact inventoried authored-target role for an invalid send.
    #[doc(hidden)]
    pub fn selected_send_authored_target_word(
        &self,
        request: &SelectedSendRequest,
    ) -> Result<Option<ExecutionWord>, SelectedSendFailure> {
        let holder = self.validate_selected_send_request(request)?;
        match holder.target {
            SelectedSendTarget::InvalidTraceable {
                role: SelectedSendAuthoredTargetRole::TargetArgument,
            } => self
                .x_regs
                .first()
                .copied()
                .map(Some)
                .ok_or(SelectedSendFailure::StaleRequest),
            _ => Ok(None),
        }
    }

    /// Original function identity and argument extent for the selected send error frame.
    #[doc(hidden)]
    pub fn selected_send_badarg_signature(
        &self,
        request: &SelectedSendRequest,
    ) -> Result<(&'static str, usize), SelectedSendFailure> {
        let holder = self.validate_selected_send_request(request)?;
        match holder.site {
            SelectedSendSite::Opcode => Ok(("send", 2)),
            SelectedSendSite::External {
                function, arity, ..
            } if matches!(arity, 2 | 3) => Ok((function, usize::from(arity))),
            _ => Err(SelectedSendFailure::StaleRequest),
        }
    }

    /// Whether this send must install its public send badarg.
    #[doc(hidden)]
    pub fn selected_send_requires_badarg(
        &self,
        request: &SelectedSendRequest,
    ) -> Result<bool, SelectedSendFailure> {
        Ok(matches!(
            self.validate_selected_send_request(request)?.target,
            SelectedSendTarget::MissingRegistered { .. }
                | SelectedSendTarget::InvalidTraceable { .. }
        ))
    }

    /// Whether the retry-safe synthetic badarg is already resident.
    #[doc(hidden)]
    pub fn selected_send_badarg_prepared(
        &self,
        request: &SelectedSendRequest,
    ) -> Result<bool, SelectedSendFailure> {
        let holder = self.validate_selected_send_request(request)?;
        Ok(holder.badarg_prepared)
    }

    /// Atomically install and mark the synthetic badarg before any trace
    /// publication.
    #[doc(hidden)]
    pub fn install_selected_send_badarg(
        &mut self,
        request: &SelectedSendRequest,
        exception: ResidentException,
    ) -> Result<(), SelectedSendFailure> {
        let holder = self.validate_selected_send_request(request)?;
        if holder.badarg_prepared
            || self.exception.is_some()
            || !matches!(
                holder.target,
                SelectedSendTarget::MissingRegistered { .. }
                    | SelectedSendTarget::InvalidTraceable { .. }
            )
        {
            return Err(SelectedSendFailure::StaleRequest);
        }
        let holder = self
            .selected_send
            .as_mut()
            .and_then(SelectedSendState::ready_mut)
            .ok_or(SelectedSendFailure::StaleRequest)?;
        self.exception = Some(exception);
        holder.badarg_prepared = true;
        Ok(())
    }

    /// Qualify an original local Port command error without rewriting its target.
    #[doc(hidden)]
    pub fn selected_port_send_badarg_matches(
        &self,
        request: &SelectedSendRequest,
        port: &dreamvm_term::Port,
        domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<bool, SelectedSendFailure> {
        let holder = self.validate_selected_send_request(request)?;
        Ok(port.local_parts(domain).is_some()
            && matches!(
                &holder.target,
                SelectedSendTarget::Port { port: original, operation: dreamvm_port::ResidentPortBang::Command { .. }, .. }
                    if original.local_parts(domain).is_some() && original == port
            ))
    }

    /// Install the existing send error on its exact original Port command seat.
    #[doc(hidden)]
    pub fn install_selected_port_send_badarg(
        &mut self,
        request: &SelectedSendRequest,
        port: &dreamvm_term::Port,
        domain: &dreamvm_term::VmIdentityDomain,
        exception: ResidentException,
    ) -> Result<(), SelectedSendFailure> {
        if !self.selected_port_send_badarg_matches(request, port, domain)?
            || self
                .validate_selected_send_request(request)?
                .badarg_prepared
            || self.exception.is_some()
        {
            return Err(SelectedSendFailure::StaleRequest);
        }
        let holder = self
            .selected_send
            .as_mut()
            .and_then(SelectedSendState::ready_mut)
            .ok_or(SelectedSendFailure::StaleRequest)?;
        self.exception = Some(exception);
        holder.badarg_prepared = true;
        Ok(())
    }

    /// Whether the exact send holder already owns its bounded detach session.
    #[doc(hidden)]
    pub fn selected_send_detach_installed(
        &self,
        request: &SelectedSendRequest,
    ) -> Result<bool, SelectedSendFailure> {
        Ok(self
            .validate_selected_send_request(request)?
            .detach
            .is_some())
    }

    /// Install one freshly preadmitted bounded detach into its exact holder.
    #[doc(hidden)]
    pub fn install_selected_send_detach(
        &mut self,
        request: &SelectedSendRequest,
        detach: dreamvm_process::ResidentSendSourceDetachSession,
    ) -> Result<(), SelectedSendFailure> {
        self.validate_selected_send_request(request)?;
        let holder = self
            .selected_send
            .as_mut()
            .and_then(SelectedSendState::ready_mut)
            .ok_or(SelectedSendFailure::StaleRequest)?;
        if holder.detach.is_some() {
            return Err(SelectedSendFailure::StaleRequest);
        }
        holder.detach = Some(detach);
        Ok(())
    }

    /// Lend one installed bounded detach without releasing holder authority.
    #[doc(hidden)]
    pub fn with_selected_send_detach_mut<R>(
        &mut self,
        request: &SelectedSendRequest,
        use_detach: impl FnOnce(&mut dreamvm_process::ResidentSendSourceDetachSession) -> R,
    ) -> Result<R, SelectedSendFailure> {
        self.validate_selected_send_request(request)?;
        let detach = self
            .selected_send
            .as_mut()
            .and_then(SelectedSendState::ready_mut)
            .and_then(|holder| holder.detach.as_mut())
            .ok_or(SelectedSendFailure::StaleRequest)?;
        Ok(use_detach(detach))
    }

    /// Move one ready bounded detach into its single finish terminal.
    #[doc(hidden)]
    pub fn take_selected_send_detach(
        &mut self,
        request: &SelectedSendRequest,
    ) -> Result<dreamvm_process::ResidentSendSourceDetachSession, SelectedSendFailure> {
        self.validate_selected_send_request(request)?;
        self.selected_send
            .as_mut()
            .and_then(SelectedSendState::ready_mut)
            .and_then(|holder| holder.detach.take())
            .ok_or(SelectedSendFailure::StaleRequest)
    }

    /// Restore a move-only detach when its final publication may retry.
    #[doc(hidden)]
    pub fn restore_selected_send_detach(
        &mut self,
        request: &SelectedSendRequest,
        detach: dreamvm_process::ResidentSendSourceDetachSession,
    ) -> Result<(), SelectedSendFailure> {
        self.install_selected_send_detach(request, detach)
    }

    /// Install bounded immutable preparation in the original selected holder.
    #[doc(hidden)]
    pub fn install_selected_owned_send_preparation(
        &mut self,
        request: &SelectedSendRequest,
        preparation: dreamvm_gc::ProcessSelectedOwnedSendPreparation,
    ) -> Result<(), SelectedSendFailure> {
        self.validate_selected_send_request(request)?;
        let holder = self
            .selected_send
            .as_mut()
            .and_then(SelectedSendState::ready_mut)
            .ok_or(SelectedSendFailure::StaleRequest)?;
        assert!(holder.owned_send_preparation.is_none());
        holder.owned_send_preparation = Some(preparation);
        Ok(())
    }

    /// Lend the existing immutable preparation for one bounded step.
    #[doc(hidden)]
    pub fn with_selected_owned_send_preparation_mut<R>(
        &mut self,
        request: &SelectedSendRequest,
        use_preparation: impl FnOnce(&mut dreamvm_gc::ProcessSelectedOwnedSendPreparation) -> R,
    ) -> Result<R, SelectedSendFailure> {
        self.validate_selected_send_request(request)?;
        let preparation = self
            .selected_send
            .as_mut()
            .and_then(SelectedSendState::ready_mut)
            .and_then(|holder| holder.owned_send_preparation.as_mut())
            .ok_or(SelectedSendFailure::StaleRequest)?;
        Ok(use_preparation(preparation))
    }

    /// Move the completed preparation to its postlease retirement terminal.
    #[doc(hidden)]
    pub fn take_selected_owned_send_preparation(
        &mut self,
        request: &SelectedSendRequest,
    ) -> Result<dreamvm_gc::ProcessSelectedOwnedSendPreparation, SelectedSendFailure> {
        self.validate_selected_send_request(request)?;
        self.selected_send
            .as_mut()
            .and_then(SelectedSendState::ready_mut)
            .and_then(|holder| holder.owned_send_preparation.take())
            .ok_or(SelectedSendFailure::StaleRequest)
    }

    /// Whether the selected holder already owns bounded immutable preparation.
    #[doc(hidden)]
    pub fn selected_owned_send_preparation_installed(
        &self,
        request: &SelectedSendRequest,
    ) -> Result<bool, SelectedSendFailure> {
        Ok(self
            .validate_selected_send_request(request)?
            .owned_send_preparation
            .is_some())
    }

    /// Move unfinished selected-send preparation into postlease cancellation.
    #[doc(hidden)]
    pub fn retire_selected_owned_send_preparation(&mut self) {
        let preparation = self
            .selected_send
            .as_mut()
            .and_then(SelectedSendState::ready_mut)
            .and_then(|holder| holder.owned_send_preparation.take());
        if let Some(preparation) = preparation {
            self.retain_resident_code_mutation_retirement(
                ResidentCodeMutationRetirement::DetachCancellation(preparation.into_cancellation()),
            );
        }
    }

    /// Record the original SEND saved call once before local target lookup.
    #[doc(hidden)]
    pub fn mark_selected_send_saved_call(&mut self, request: &SelectedSendRequest) -> bool {
        self.validate_selected_send_request(request)
            .expect("the original send remains selected");
        let holder = self
            .selected_send
            .as_mut()
            .and_then(SelectedSendState::ready_mut)
            .expect("the selected send remains ready");
        if holder.saved_call_recorded {
            false
        } else {
            holder.saved_call_recorded = true;
            true
        }
    }

    /// Borrow the one exact accepted target mode and captured token state.
    #[doc(hidden)]
    pub fn selected_send_copy_acceptance(
        &self,
        request: &SelectedSendRequest,
    ) -> Result<
        Option<(&dreamvm_process::PreparedResidentSendCopyAcceptance, bool)>,
        SelectedSendFailure,
    > {
        let holder = self.validate_selected_send_request(request)?;
        Ok(holder
            .copy_acceptance
            .as_ref()
            .map(|receipt| (receipt, holder.copy_token_accepted)))
    }

    /// Retain the live lookup receipt before publishing sequential effects.
    #[doc(hidden)]
    pub fn install_selected_send_copy_acceptance(
        &mut self,
        request: &SelectedSendRequest,
        receipt: dreamvm_process::PreparedResidentSendCopyAcceptance,
        token_accepted: bool,
    ) {
        self.validate_selected_send_request(request)
            .expect("the original send remains selected");
        let holder = self
            .selected_send
            .as_mut()
            .and_then(SelectedSendState::ready_mut)
            .expect("the selected send remains ready");
        assert!(
            holder.copy_acceptance.is_none(),
            "the target lookup is accepted once"
        );
        holder.copy_acceptance = Some(receipt);
        holder.copy_token_accepted = token_accepted;
    }

    /// Take the original rooted token only at the selected send terminal.
    #[doc(hidden)]
    pub fn take_selected_send_deferred_token(
        &mut self,
        request: &SelectedSendRequest,
    ) -> Result<Option<dreamvm_process::PreparedResidentSeqTraceSend>, SelectedSendFailure> {
        self.validate_selected_send_request(request)?;
        let holder = self
            .selected_send
            .as_mut()
            .and_then(SelectedSendState::ready_mut)
            .expect("the selected send remains ready");
        Ok(holder
            .detach
            .as_mut()
            .and_then(|detach| detach.take_deferred_send_token()))
    }

    /// Admit the original local send's postlease retirement seat before lookup.
    #[doc(hidden)]
    pub fn reserve_selected_send_retirement(
        &mut self,
        request: &SelectedSendRequest,
    ) -> Result<(), SelectedSendFailure> {
        self.validate_selected_send_request(request)?;
        let holder = self
            .selected_send
            .as_mut()
            .and_then(SelectedSendState::ready_mut)
            .expect("the selected send remains ready");
        if holder.copy_retirement.capacity() < 2 {
            holder
                .copy_retirement
                .try_reserve_exact(2)
                .map_err(|_| SelectedSendFailure::Detach)?;
        }
        Ok(())
    }

    /// Move the preadmitted empty seat into the final no-copy terminal.
    #[doc(hidden)]
    pub fn take_selected_send_retirement(
        &mut self,
        request: &SelectedSendRequest,
    ) -> Vec<(
        dreamvm_process::PreparedResidentSignalDelivery,
        Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>,
    )> {
        self.validate_selected_send_request(request)
            .expect("the original send remains selected");
        let holder = self
            .selected_send
            .as_mut()
            .and_then(SelectedSendState::ready_mut)
            .expect("the selected send remains ready");
        std::mem::take(&mut holder.copy_retirement)
    }

    /// Test the exact prepared token's reset generation without moving its root.
    #[doc(hidden)]
    pub fn selected_send_deferred_token_current(
        &self,
        request: &SelectedSendRequest,
    ) -> Result<Option<bool>, SelectedSendFailure> {
        Ok(self
            .validate_selected_send_request(request)?
            .detach
            .as_ref()
            .and_then(|detach| detach.deferred_send_token_current()))
    }

    /// Settle one accepted local copy before its virtual SEND debit.
    #[doc(hidden)]
    pub fn settle_selected_send_copy(&mut self, request: &SelectedSendRequest, debit: u32) {
        self.validate_selected_send_request(request)
            .expect("a copy receipt retains its selected send");
        let holder = self
            .selected_send
            .as_mut()
            .and_then(SelectedSendState::ready_mut)
            .expect("the selected send remains ready");
        assert!(!holder.copy_settled, "a selected copy is settled once");
        holder.copy_settled = true;
        self.charge_reductions(debit);
    }

    /// Infallibly acknowledge a prevalidated send after every publication.
    ///
    /// [`Self::validate_selected_send_completion`] checks the holder,
    /// message register, and next instruction before any trace or payload can
    /// become visible. No interpreter mutation occurs between that check and
    /// this commit.
    #[doc(hidden)]
    pub fn complete_selected_send(&mut self, request: SelectedSendRequest, result: ExecutionWord) {
        self.validate_selected_send_request(&request)
            .expect("a published selected send retains its prevalidated holder");
        let site = self
            .selected_send
            .as_ref()
            .and_then(SelectedSendState::ready)
            .expect("a validated selected send retains its holder")
            .site;
        self.complete_selected_send_site(site, result);
        self.retire_selected_owned_send_preparation();
        self.selected_send = None;
    }

    pub(crate) fn complete_selected_send_site(
        &mut self,
        site: SelectedSendSite,
        result: ExecutionWord,
    ) {
        self.x_regs[0] = result;
        self.gates.clear_paid_call_source();
        self.charge_virtual_reductions(match site {
            SelectedSendSite::External { arity: 3, .. } => dreamvm_bif_erlang::SEND3_COST,
            _ => dreamvm_bif_erlang::SEND_COST,
        });
        match site {
            SelectedSendSite::Opcode | SelectedSendSite::External { tail: false, .. } => {
                self.ip = self
                    .ip
                    .checked_add(1)
                    .expect("a published selected send retains its next instruction");
            }
            SelectedSendSite::External { tail: true, .. } => {
                assert!(!self.direct_tail_return_pending);
                assert!(!self.direct_tail_return_after_yielding);
                self.direct_tail_return_pending = true;
            }
        }
    }

    /// Qualify a drain-only port wait without consuming its resident arguments.
    #[doc(hidden)]
    pub fn selected_busy_port_send_resume(
        &self,
        request: &SelectedSendRequest,
    ) -> Result<dreamvm_error::BusyPortSendResumeRequest, SelectedSendFailure> {
        let holder = self.validate_selected_send_request(request)?;
        if holder.policy.nosuspend
            || holder.badarg_prepared
            || !matches!(
                holder.target,
                SelectedSendTarget::Port {
                    operation: dreamvm_port::ResidentPortBang::Command { .. },
                    ..
                }
            )
        {
            return Err(SelectedSendFailure::StaleRequest);
        }
        Ok(dreamvm_error::BusyPortSendResumeRequest::new(
            request.generation,
            request.resume_ip,
        ))
    }

    /// Charge an actual unsent busy attempt only after its trap is installed.
    #[doc(hidden)]
    pub fn park_selected_busy_port_send(&mut self, request: &SelectedSendRequest) {
        self.selected_busy_port_send_resume(request)
            .expect("an installed busy wait retains its original send holder");
        let holder = self
            .validate_selected_send_request(request)
            .expect("the same busy attempt remains resident");
        let cost = match holder.site {
            SelectedSendSite::External { arity: 3, .. } => dreamvm_bif_erlang::SEND3_COST,
            _ => dreamvm_bif_erlang::SEND_COST,
        };
        self.charge_virtual_reductions(cost);
    }

    /// Consume only the exact unsent attempt, leaving IP and X0/X1 unchanged.
    /// Ordinary dispatch then resolves the original authored target again.
    #[doc(hidden)]
    pub fn resume_busy_port_send(
        &mut self,
        request: dreamvm_error::BusyPortSendResumeRequest,
    ) -> Result<(), SelectedSendFailure> {
        self.validate_busy_port_send_resume(request)?;
        self.retire_selected_owned_send_preparation();
        self.selected_send = None;
        Ok(())
    }

    /// Validate only the original busy attempt before the resume latch commits.
    #[doc(hidden)]
    pub fn validate_busy_port_send_resume(
        &self,
        request: dreamvm_error::BusyPortSendResumeRequest,
    ) -> Result<(), SelectedSendFailure> {
        let original = SelectedSendRequest {
            generation: request.generation(),
            resume_ip: request.resume_ip(),
            _thread_bound: core::marker::PhantomData,
        };
        self.selected_busy_port_send_resume(&original)?;
        Ok(())
    }

    /// Consume one selected send after its destination-scoped trap is seated.
    ///
    /// The trap owns the eventual result, so this commit advances only the
    /// lexical continuation and reduction charge. A tail call retains the
    /// same direct-return credit used by the existing selected port terminal.
    #[doc(hidden)]
    pub fn complete_selected_send_trap(&mut self, request: SelectedSendRequest) {
        self.validate_selected_send_request(&request)
            .expect("a trapped selected send retains its prevalidated holder");
        let site = self
            .selected_send
            .as_ref()
            .and_then(SelectedSendState::ready)
            .expect("a validated trapped send retains its holder")
            .site;
        self.charge_virtual_reductions(match site {
            SelectedSendSite::External { arity: 3, .. } => dreamvm_bif_erlang::SEND3_COST,
            _ => dreamvm_bif_erlang::SEND_COST,
        });
        match site {
            SelectedSendSite::Opcode | SelectedSendSite::External { tail: false, .. } => {
                self.ip = self
                    .ip
                    .checked_add(1)
                    .expect("a trapped selected send retains its next instruction");
            }
            SelectedSendSite::External { tail: true, .. } => {
                assert!(!self.direct_tail_return_pending);
                assert!(!self.direct_tail_return_after_yielding);
                self.direct_tail_return_pending = true;
            }
        }
        self.retire_selected_owned_send_preparation();
        self.selected_send = None;
    }

    /// Retire a traced invalid send after its preinstalled badarg is visible.
    #[doc(hidden)]
    pub fn complete_selected_send_badarg(&mut self, request: SelectedSendRequest) {
        let holder = self
            .validate_selected_send_request(&request)
            .expect("a published invalid send retains its exact holder");
        assert!(holder.badarg_prepared);
        assert!(self.exception.is_some());
        self.retire_selected_owned_send_preparation();
        self.selected_send = None;
    }

    /// Clear a failed send boundary so it cannot replay after containment.
    #[doc(hidden)]
    pub fn abort_selected_send(
        &mut self,
        request: &SelectedSendRequest,
    ) -> Result<(), SelectedSendFailure> {
        self.validate_selected_send_request(request)?;
        self.retire_selected_owned_send_preparation();
        self.selected_send = None;
        Ok(())
    }

    fn validate_runtime_debugger_send_request(
        &self,
        request: &RuntimeDebuggerSendRequest,
    ) -> Result<&ResidentStatelessBifCohort, SelectedSendFailure> {
        let holder = self
            .gates
            .resident_stateless_bif()
            .as_ref()
            .ok_or(SelectedSendFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.resume_ip != self.ip
            || holder.target != ResidentBifTarget::RuntimeDebuggerNotify
            || holder.destination != Register::X(0)
            || holder.fail != Label::NO_FAIL
            || holder.arguments.len() != 3
            || holder.runtime_debugger_notify.is_none()
            || !matches!(holder.terminal, Some(ResidentStatelessBifTerminal::Return))
            || holder.result == self.nil_word
        {
            return Err(SelectedSendFailure::StaleRequest);
        }
        Ok(holder)
    }

    /// Resolve the debugger destination without exposing the retained event.
    #[doc(hidden)]
    pub fn runtime_debugger_send_target(
        &self,
        request: &RuntimeDebuggerSendRequest,
    ) -> Result<Pid, SelectedSendFailure> {
        Ok(self
            .validate_runtime_debugger_send_request(request)?
            .runtime_debugger_notify
            .as_ref()
            .expect("a validated debugger request retains its routing answer")
            .debugger
            .clone())
    }

    /// Lend the exact resident debugger envelope to the scheduler terminal.
    #[doc(hidden)]
    pub fn runtime_debugger_send_message_word(
        &self,
        request: &RuntimeDebuggerSendRequest,
    ) -> Result<ExecutionWord, SelectedSendFailure> {
        Ok(self.validate_runtime_debugger_send_request(request)?.result)
    }

    /// Build the exact runtime BIF result before any debugger send becomes
    /// visible.
    #[doc(hidden)]
    pub fn prepare_runtime_debugger_send_completion(
        &self,
        request: &RuntimeDebuggerSendRequest,
        delivered: bool,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        atom_table: &dreamvm_atom_table::AtomTable,
    ) -> Result<ExecutionWord, SelectedSendFailure> {
        self.validate_runtime_debugger_send_request(request)?;
        let atom = atom_table
            .existing(if delivered { "ok" } else { "noproc" })
            .ok_or(SelectedSendFailure::StaleRequest)?;
        terms
            .atom_word(&atom)
            .map_err(|_| SelectedSendFailure::StaleRequest)
    }

    /// Infallibly replace the delivered envelope after every publication.
    #[doc(hidden)]
    pub fn complete_runtime_debugger_send(
        &mut self,
        request: RuntimeDebuggerSendRequest,
        result: ExecutionWord,
    ) {
        self.validate_runtime_debugger_send_request(&request)
            .expect("a published debugger send retains its prevalidated holder");
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .expect("a validated debugger request retains its holder");
        holder.result = result;
        holder.runtime_debugger_notify = None;
    }

    /// Retire a failed runtime debugger send without replaying its envelope.
    #[doc(hidden)]
    pub fn abort_runtime_debugger_send(
        &mut self,
        request: &RuntimeDebuggerSendRequest,
    ) -> Result<(), SelectedSendFailure> {
        self.validate_runtime_debugger_send_request(request)?;
        self.clear_resident_stateless_bif();
        Ok(())
    }
}
