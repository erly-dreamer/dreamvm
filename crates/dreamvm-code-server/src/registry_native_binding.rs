//! Exact generation admission for the service-owned native binding boundary.
use super::*;
use dreamvm_native_code::NativeCodeGenerationJoinRequest;

/// Why an exact generation cannot admit a native binding transaction.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NativeGenerationBindingRejection {
    /// The code server has closed all new admission.
    #[error("code server is closed")]
    Closed,
    /// This VM has no paired native service construction.
    #[error("native service is disabled")]
    Disabled,
    /// Backend provenance belongs to another native service construction.
    #[error("native service provenance is foreign")]
    ForeignService,
    /// The callable owner is not this server's exact retained generation.
    #[error("callable generation is foreign or stale")]
    ForeignGeneration,
    /// Complete publication has not sealed the selected native generation.
    #[error("native generation is not sealed")]
    Unsealed,
    /// This generation already consumed its sole binding transaction grant.
    #[error("native generation binding grant is already issued")]
    AlreadyIssued,
    /// Old-generation entry is closed by a pending or killing purge.
    #[error("old generation purge has closed admission")]
    PurgeClosed,
    /// The exact native record, lifecycle or route revision changed.
    #[error("native generation binding claim is stale")]
    Stale,
}

/// Refusal retaining the exact move-only service provenance request.
#[doc(hidden)]
pub struct NativeGenerationBindingRefusal {
    /// Typed admission failure, carrying no executable or generation identity.
    pub reason: NativeGenerationBindingRejection,
    /// Original request; no generation grant is restored by refusal.
    pub request: NativeCodeGenerationJoinRequest,
}
impl std::fmt::Debug for NativeGenerationBindingRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeGenerationBindingRefusal")
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

/// Sole issued generation grant awaiting late service binding admission.
///
/// The service owns its separate BindingOpen and unpublished binding. This
/// claim exposes no seal, generation number, module owner or invocation API.
#[doc(hidden)]
#[must_use = "abandoning this claim consumes the generation binding grant"]
pub struct NativeGenerationBindingClaim {
    record: Arc<GenerationRecord>,
    callable: Weak<CallableGenerationRecord>,
    revision: u64,
    request: NativeCodeGenerationJoinRequest,
}
impl std::fmt::Debug for NativeGenerationBindingClaim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeGenerationBindingClaim")
            .finish_non_exhaustive()
    }
}

/// Retained exact generation admission owned by a service binding.
///
/// This retains only the exact activated module and generation records. The
/// service owns artifact, statepoint packet, binding directory and publication;
/// invocation independently requires the production scheduler RunLease.
#[doc(hidden)]
#[must_use = "a native binding must retain its exact generation admission"]
pub struct NativeGenerationAdmissionLease {
    record: Arc<GenerationRecord>,
    callable: Weak<CallableGenerationRecord>,
}
impl NativeGenerationAdmissionLease {
    /// Borrow the exact activated module whose publication admitted this binding.
    pub fn module(&self) -> &ActivatedExecutionModule {
        &self.record.module
    }

    /// Whether an actual activation belongs to this exact admitted binding.
    ///
    /// This compares the retained callable allocation, including its code
    /// server provenance. It does not admit entry, reopen purge, or create an
    /// activation lease. The service still owns binding admission and native
    /// execution additionally requires the scheduler's current RunLease.
    pub fn matches_callable_activation(&self, callable: &CallableGenerationLease) -> bool {
        Weak::ptr_eq(&self.callable, &Arc::downgrade(&callable.record))
    }

    /// Whether the original callable generation still has a strong owner.
    ///
    /// Purge and the last activation end it. The result may become stale
    /// immediately and grants no admission.
    pub fn callable_is_alive(&self) -> bool {
        self.callable.strong_count() != 0
    }
}
impl std::fmt::Debug for NativeGenerationAdmissionLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeGenerationAdmissionLease")
            .finish_non_exhaustive()
    }
}

impl CodeServer {
    fn native_binding_route(
        &self,
        callable: &Arc<CallableGenerationRecord>,
    ) -> Result<(ModuleGeneration, &CommittedGenerationSeal), NativeGenerationBindingRejection>
    {
        use NativeGenerationBindingRejection as Error;
        if self.closed {
            return Err(Error::Closed);
        }
        let authority = self
            .native_generation_authority
            .as_ref()
            .ok_or(Error::Disabled)?;
        let entry = self
            .modules
            .get(callable.module.module().module_name())
            .ok_or(Error::ForeignGeneration)?;
        let (generation, seal) = if entry
            .callable
            .as_ref()
            .is_some_and(|record| Arc::ptr_eq(record, callable))
        {
            if !entry
                .curr
                .as_ref()
                .is_some_and(|module| Arc::ptr_eq(module, &callable.module))
            {
                return Err(Error::ForeignGeneration);
            }
            (
                ModuleGeneration::Current,
                entry.native_generation.as_ref().ok_or(Error::Unsealed)?,
            )
        } else if let Some(old) = entry
            .callable_old
            .as_ref()
            .filter(|old| Arc::ptr_eq(old.record(), callable))
        {
            match old {
                CallableOldGeneration::Old(_) => {}
                CallableOldGeneration::PurgePending { control, .. }
                | CallableOldGeneration::PurgeKilling { control, .. } => {
                    if control.current() != Some(CallablePurgeResolution::Aborted) {
                        return Err(Error::PurgeClosed);
                    }
                }
            }
            if !entry
                .old
                .as_ref()
                .is_some_and(|module| Arc::ptr_eq(module, &callable.module))
            {
                return Err(Error::ForeignGeneration);
            }
            (
                ModuleGeneration::Old,
                entry
                    .native_generation_old
                    .as_ref()
                    .ok_or(Error::Unsealed)?,
            )
        } else {
            return Err(Error::ForeignGeneration);
        };
        if !Arc::ptr_eq(&seal.record.authority, authority)
            || !Arc::ptr_eq(&seal.record.module, &callable.module)
        {
            return Err(Error::ForeignGeneration);
        }
        let snapshot = seal.record.snapshot();
        let expected = match generation {
            ModuleGeneration::Current => CommittedGenerationLifecycle::Current,
            ModuleGeneration::Old => CommittedGenerationLifecycle::Old,
        };
        if snapshot.state != Some(expected) || snapshot.revision_exhausted {
            return Err(Error::Stale);
        }
        Ok((generation, seal))
    }

    /// Issue the sole exact-generation grant for one service binding transaction.
    ///
    /// # Errors
    /// Refuses closed, foreign, unsealed, purging or already-issued generations
    /// without consuming the original provenance request or callable lease.
    #[doc(hidden)]
    pub fn prepare_native_generation_binding(
        &mut self,
        callable: &CallableGenerationLease,
        request: NativeCodeGenerationJoinRequest,
    ) -> Result<NativeGenerationBindingClaim, NativeGenerationBindingRefusal> {
        use NativeGenerationBindingRejection as Error;
        let refusal = |reason, request| NativeGenerationBindingRefusal { reason, request };
        if self.closed {
            return Err(refusal(Error::Closed, request));
        }
        let Some(authority) = self.native_generation_authority.as_ref() else {
            return Err(refusal(Error::Disabled, request));
        };
        let request = authority
            ._service
            .join_backend_request(request)
            .map_err(|request| refusal(Error::ForeignService, request))?;
        let (generation, record, revision) = {
            let (generation, seal) = match self.native_binding_route(&callable.record) {
                Ok(route) => route,
                Err(reason) => return Err(refusal(reason, request)),
            };
            if seal.binding_open_issued {
                return Err(refusal(Error::AlreadyIssued, request));
            }
            (
                generation,
                Arc::clone(&seal.record),
                seal.record.snapshot().revision,
            )
        };
        let entry = self
            .modules
            .get_mut(callable.module().module().module_name())
            .expect("validated exact module remains installed");
        let seal = match generation {
            ModuleGeneration::Current => entry.native_generation.as_mut(),
            ModuleGeneration::Old => entry.native_generation_old.as_mut(),
        }
        .expect("validated exact seal remains installed");
        seal.binding_open_issued = true;
        Ok(NativeGenerationBindingClaim {
            record,
            callable: Arc::downgrade(&callable.record),
            revision,
            request,
        })
    }

    /// Consume the claim after exact late generation and service revalidation.
    ///
    /// # Errors
    /// Returns the original service request on refusal and abandons the claimed
    /// generation grant. No artifact or service binding is published here.
    #[doc(hidden)]
    pub fn finish_native_generation_binding(
        &self,
        claim: NativeGenerationBindingClaim,
    ) -> Result<NativeGenerationAdmissionLease, NativeGenerationBindingRefusal> {
        use NativeGenerationBindingRejection as Error;
        let NativeGenerationBindingClaim {
            record,
            callable,
            revision,
            request,
        } = claim;
        let refusal = |reason, request| NativeGenerationBindingRefusal { reason, request };
        if self.closed {
            return Err(refusal(Error::Closed, request));
        }
        let Some(authority) = self.native_generation_authority.as_ref() else {
            return Err(refusal(Error::Disabled, request));
        };
        let request = authority
            ._service
            .join_backend_request(request)
            .map_err(|request| refusal(Error::ForeignService, request))?;
        let Some(callable) = callable.upgrade() else {
            return Err(refusal(Error::Stale, request));
        };
        let (_, seal) = match self.native_binding_route(&callable) {
            Ok(route) => route,
            Err(reason) => return Err(refusal(reason, request)),
        };
        if !seal.binding_open_issued
            || !Arc::ptr_eq(&seal.record, &record)
            || record.snapshot().revision != revision
        {
            return Err(refusal(Error::Stale, request));
        }
        Ok(NativeGenerationAdmissionLease {
            record,
            callable: Arc::downgrade(&callable),
        })
    }

    /// Revalidate retained generation admission before attaching another
    /// service-owned artifact view.
    ///
    /// This checks exact service pairing, callable identity, native record,
    /// and the current or open-old route. It does not issue a generation
    /// grant or create callable, publication, invocation, or purge authority.
    ///
    /// # Errors
    /// Returns the original service request when the admission is foreign,
    /// stale, closed, or no longer on a callable route.
    #[doc(hidden)]
    pub fn revalidate_native_generation_admission(
        &self,
        callable: &CallableGenerationLease,
        admission: &NativeGenerationAdmissionLease,
        request: NativeCodeGenerationJoinRequest,
    ) -> Result<(), NativeGenerationBindingRefusal> {
        use NativeGenerationBindingRejection as Error;
        let refusal = |reason, request| NativeGenerationBindingRefusal { reason, request };
        if self.closed {
            return Err(refusal(Error::Closed, request));
        }
        let Some(authority) = self.native_generation_authority.as_ref() else {
            return Err(refusal(Error::Disabled, request));
        };
        let request = authority
            ._service
            .join_backend_request(request)
            .map_err(|request| refusal(Error::ForeignService, request))?;

        if !admission.matches_callable_activation(callable) {
            return Err(refusal(Error::ForeignGeneration, request));
        }
        let (_, seal) = match self.native_binding_route(&callable.record) {
            Ok(route) => route,
            Err(reason) => return Err(refusal(reason, request)),
        };
        if !Arc::ptr_eq(&seal.record, &admission.record) {
            return Err(refusal(Error::ForeignGeneration, request));
        }
        Ok(())
    }
}
