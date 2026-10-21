//! Detaching owned terms, cohorts and exit fanouts from a process scope.

use super::*;

/// Why one process-owned execution value could not become an immutable owner.
#[derive(Debug)]
#[doc(hidden)]
pub enum ProcessOwnedTermDetachFailure {
    /// The source word is malformed, stale, foreign, or not a BEAM value.
    Source(RegionSetTermRefRejection),
    /// A source immediate could not project canonical identity.
    Projection(RegionSetTermProjectionRejection),
    /// A validated inline source could not enter the portable representation.
    PortableImmediate(PortableImmediateRejection),
    /// The compound source graph could not be copied into a unique Fragment.
    Fragment(RegionSetFragmentDetachRejection),
    /// The unique Fragment could not publish immutable root ownership.
    Publication(OwnedTermPublicationRejection),
    /// The one-root detach kernel returned a different exported-root cardinality.
    RootCardinality {
        /// Number of immutable roots published by the consumed Fragment.
        observed: usize,
    },
}

/// Why one process-owned value could not become a move-only detached value.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ProcessDetachedTermDetachFailure {
    /// RegionSet classification or inverse copy rejected before publication.
    Detach(RegionSetDetachedTermDetachRejection),
}

/// Why one prepared resident build could not publish a detached result.
///
/// `Build` is a prepublication rejection: every admitted source root remains
/// available for retry. `Detach` follows the resident owner swap but still
/// precedes reply publication; callers must contain it as a fatal target-side
/// settlement rather than retrying an unrooted constructed result.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ProcessDetachedTermBuildFailure {
    /// Direct construction rejected before replacing the resident owner.
    Build(RegionSetTermBuildRejection),
    /// The committed resident result could not enter detached ownership.
    Detach(RegionSetDetachedTermDetachRejection),
}

/// Why one tuple child could not become an immutable owner.
#[derive(Debug)]
#[doc(hidden)]
pub enum ProcessOwnedTupleElementDetachFailure {
    /// The source tuple or requested child could not be projected.
    Projection(RegionSetTermProjectionRejection),
    /// The source was not a tuple with the requested child.
    NotTuple,
    /// The projected child could not become an immutable owner.
    Detach(ProcessOwnedTermDetachFailure),
}

/// Why one exact process-owned root cohort could not become immutable.
#[derive(Debug)]
#[doc(hidden)]
pub enum ProcessOwnedTermCohortDetachFailure {
    /// A terminal cohort must contain at least one semantic role.
    Empty,
    /// Exact projection or output scratch could not be reserved.
    Scratch,
    /// One source word is malformed, stale, foreign, or not a BEAM value.
    Source {
        /// Caller-defined role ordinal.
        index: usize,
        /// Exact source-owner rejection.
        rejection: RegionSetTermRefRejection,
    },
    /// One source immediate could not project canonical identity.
    Projection {
        /// Caller-defined role ordinal.
        index: usize,
        /// Exact lexical projection rejection.
        rejection: RegionSetTermProjectionRejection,
    },
    /// A validated inline source could not enter the portable representation.
    PortableImmediate {
        /// Caller-defined role ordinal.
        index: usize,
        /// Exact portable-immediate rejection.
        rejection: PortableImmediateRejection,
    },
    /// The compound source cohort could not be copied into one unique Fragment.
    Fragment(RegionSetFragmentDetachRejection),
    /// The unique Fragment could not publish its complete immutable roots.
    Publication(OwnedTermPublicationRejection),
    /// The detach kernel did not publish the exact compound-role cardinality.
    RootCardinality {
        /// Number of compound roles selected from the source cohort.
        expected: usize,
        /// Number of immutable roots published by the consumed Fragment.
        observed: usize,
    },
    /// The final ordered roles could not publish as one exact cohort.
    Cohort(OwnedTermCohortRejection),
}

/// One bounded step of a process-owned cohort detach.
#[doc(hidden)]
pub enum ProcessOwnedTermCohortDetachProgress {
    /// One charged semantic unit completed without publication.
    Pending { work_charged: usize },
    /// The unchanged lower continuation needs one exact capacity family.
    NeedCapacity {
        work_charged: usize,
        need: RegionSetFragmentDetachCapacityNeed,
    },
    /// One rooted Hybrid descendant needs an inventoried placeholder or fill.
    NeedResidentSemanticRoot {
        work_charged: usize,
        need: PreparedMapUpdateResidentSemanticRootNeed,
        placeholder_prepared: bool,
    },
    /// A completed logical entry needs allocation-only retry.
    NeedEntryAllocation { work_charged: usize },
    /// Every logical compound root is ready for one final cohort publication.
    Ready { work_charged: usize },
}

/// Move-only process owner for one bounded immutable cohort detach.
#[doc(hidden)]
pub struct ProcessOwnedTermCohortDetachSession {
    pub(super) roles: Vec<ProcessOwnedTermCohortProjection>,
    pub(super) outputs: Vec<OwnedTerm>,
    pub(super) compound_count: usize,
    pub(super) detach: Option<RegionSetFragmentDetachSession>,
}

/// Inert custody of the original bounded source transaction and its outputs.
/// Moving this carrier grants no root projection or destination authority.
#[doc(hidden)]
#[must_use = "source transaction custody must restore or retire"]
pub struct ProcessOwnedTermCohortDetachSessionTransfer {
    pub(super) roles: Vec<ProcessOwnedTermCohortProjection>,
    pub(super) outputs: Vec<OwnedTerm>,
    pub(super) compound_count: usize,
    pub(super) detach: Option<dreamvm_term::RegionSetFragmentDetachSessionTransfer>,
}

/// Immutable outputs withdrawn from a cancelled process cohort detach.
/// This owner has no execution seat or resume operation.
#[doc(hidden)]
pub struct ProcessOwnedTermCohortDetachCancellation {
    roles: Vec<ProcessOwnedTermCohortProjection>,
    outputs: Vec<OwnedTerm>,
    detach: Option<dreamvm_term::RegionSetFragmentDetachCancellation>,
}

impl ProcessOwnedTermCohortDetachCancellation {
    /// Retire all partial outputs, preserving the first cleanup incident.
    ///
    /// # Errors
    /// Returns the first panic after the remaining outputs retire.
    pub fn retire(self) -> std::thread::Result<()> {
        let Self {
            roles,
            outputs,
            detach,
        } = self;
        let mut incident = None;
        let mut record = |result: std::thread::Result<()>| {
            if let Err(error) = result {
                if incident.is_none() {
                    incident = Some(error);
                } else if let Err(payload) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(error)))
                {
                    core::mem::forget(payload);
                }
            }
        };
        for role in roles {
            if let ProcessOwnedTermCohortProjection::Inline(owned) = role {
                record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop(owned),
                )));
            }
        }
        for output in outputs {
            record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(output),
            )));
        }
        if let Some(detach) = detach {
            record(detach.retire());
        }
        incident.map_or(Ok(()), Err)
    }
}

impl ProcessOwnedTermCohortDetachSession {
    /// Consume execution seats locally and retain only immutable partial outputs.
    #[must_use]
    pub fn into_cancellation(self) -> ProcessOwnedTermCohortDetachCancellation {
        let Self {
            roles,
            outputs,
            compound_count: _,
            detach,
        } = self;
        ProcessOwnedTermCohortDetachCancellation {
            roles,
            outputs,
            detach: detach.map(RegionSetFragmentDetachSession::into_cancellation),
        }
    }

    /// Visit every source root retained by the suspended lower transaction.
    pub fn visit_roots_mut<'roots>(&'roots mut self, visit: impl FnMut(&'roots mut ExecutionWord)) {
        if let Some(detach) = &mut self.detach {
            detach.visit_roots_mut(visit);
        }
    }

    /// Exact number of roots exposed by [`Self::visit_roots_mut`].
    #[must_use]
    pub fn root_count(&self) -> usize {
        self.detach
            .as_ref()
            .map_or(0, RegionSetFragmentDetachSession::root_count)
    }
}

/// Why one preallocated owner-exit fanout could not detach its source roles.
#[derive(Debug)]
#[doc(hidden)]
pub enum ProcessOwnedTermFanoutDetachFailure {
    /// At least one source role is required.
    EmptySources,
    /// At least one destination cohort is required.
    EmptyDestinations,
    /// One destination requested more ordered roles than the source provides.
    DestinationArity {
        /// Destination ordinal in caller-defined publication order.
        destination: usize,
        /// Requested prefix length for this destination.
        requested: usize,
        /// Available ordered source roles.
        available: usize,
    },
    /// Exact destination or outer fanout storage could not be reserved.
    Scratch,
    /// The one source cohort could not be detached.
    Detach(ProcessOwnedTermCohortDetachFailure),
    /// A preallocated destination failed the one-backing cohort law.
    Cohort {
        /// Destination ordinal in caller-defined publication order.
        destination: usize,
        /// Exact cohort rejection.
        rejection: OwnedTermCohortRejection,
    },
}

/// Why one replacement owner-exit reason could not enter its exact fanout.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ReplacementOwnerExitFanoutRejection {
    /// The mandatory external reason destination is absent.
    EmptyDestinations,
    /// A singular replacement reason cannot populate a multi-role cohort.
    DestinationArity {
        /// Destination ordinal in caller-defined publication order.
        destination: usize,
        /// Requested destination role count.
        requested: usize,
    },
    /// Exact destination or outer fanout storage could not be reserved.
    Storage,
}

/// Recoverable replacement owner-exit fanout failure.
///
/// The reason remains valid because every fallible allocation and schema
/// check completes before its sealed owner is duplicated or moved.
#[derive(Debug)]
#[doc(hidden)]
pub struct ReplacementOwnerExitFanoutFailure {
    reason: OwnedTerm,
    rejection: ReplacementOwnerExitFanoutRejection,
}

impl ReplacementOwnerExitFanoutFailure {
    /// Borrow the exact pre-consumption rejection.
    #[must_use]
    pub fn rejection(&self) -> &ReplacementOwnerExitFanoutRejection {
        &self.rejection
    }

    /// Recover the intact replacement reason and exact rejection.
    pub fn into_parts(self) -> (OwnedTerm, ReplacementOwnerExitFanoutRejection) {
        (self.reason, self.rejection)
    }
}

/// One exact destination-ordered fanout of immutable owned-term cohorts.
#[doc(hidden)]
#[must_use = "every owned-term cohort must publish or retire"]
pub struct OwnedTermFanout {
    cohorts: Box<[OwnedTermCohort]>,
}

/// Allocation-free consuming iteration over an owner-exit fanout.
#[doc(hidden)]
pub struct OwnedTermFanoutIntoIter {
    cohorts: std::vec::IntoIter<OwnedTermCohort>,
}

impl OwnedTermFanout {
    /// Consume the fanout in exact caller-defined destination order.
    #[must_use]
    pub fn into_cohorts(self) -> OwnedTermFanoutIntoIter {
        OwnedTermFanoutIntoIter {
            cohorts: self.cohorts.into_vec().into_iter(),
        }
    }
}

impl Iterator for OwnedTermFanoutIntoIter {
    type Item = OwnedTermCohort;

    fn next(&mut self) -> Option<Self::Item> {
        self.cohorts.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.cohorts.size_hint()
    }
}

impl DoubleEndedIterator for OwnedTermFanoutIntoIter {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.cohorts.next_back()
    }
}

/// Duplicate one sealed replacement reason into exact one-role exit cohorts.
///
/// Deferred Rust-host terminal producers can replace a previously prepared
/// owner-exit reason after the source process heap is no longer available.
/// This purpose-bound boundary accepts only one role per destination. Existing
/// trace-label roles remain owned by the prepared transaction and are not
/// detached or cloned again.
///
/// Every destination vector and the outer fanout vector are reserved before
/// the source reason is consumed. The terminal phase clones only the opaque
/// immutable owner capability and moves the original into the final cohort;
/// it performs no allocation and exposes no term view or process heap.
/// Resource owners remain valid local carriers through the shared backing.
/// Match contexts and non-values cannot enter [`OwnedTerm`].
///
/// # Errors
///
/// Returns the intact reason with an empty-destination, non-singular arity, or
/// exact-storage rejection. No error publishes a destination cohort.
#[doc(hidden)]
pub fn fanout_replacement_owner_exit_reason(
    reason: OwnedTerm,
    destination_arities: &[core::num::NonZeroUsize],
) -> Result<OwnedTermFanout, ReplacementOwnerExitFanoutFailure> {
    let reject = |reason, rejection| ReplacementOwnerExitFanoutFailure { reason, rejection };
    if destination_arities.is_empty() {
        return Err(reject(
            reason,
            ReplacementOwnerExitFanoutRejection::EmptyDestinations,
        ));
    }
    for (destination, arity) in destination_arities.iter().copied().enumerate() {
        if arity.get() != 1 {
            return Err(reject(
                reason,
                ReplacementOwnerExitFanoutRejection::DestinationArity {
                    destination,
                    requested: arity.get(),
                },
            ));
        }
    }

    if take_replacement_owner_exit_fanout_storage_fault(
        ReplacementOwnerExitFanoutStorageFault::Destinations,
    ) {
        return Err(reject(reason, ReplacementOwnerExitFanoutRejection::Storage));
    }
    let mut destinations = Vec::new();
    if destinations
        .try_reserve_exact(destination_arities.len())
        .is_err()
        || destinations.capacity() != destination_arities.len()
    {
        return Err(reject(reason, ReplacementOwnerExitFanoutRejection::Storage));
    }
    for _ in destination_arities {
        if take_replacement_owner_exit_fanout_storage_fault(
            ReplacementOwnerExitFanoutStorageFault::DestinationRole,
        ) {
            return Err(reject(reason, ReplacementOwnerExitFanoutRejection::Storage));
        }
        let storage = match OwnedTermCohort::reserve_exact_storage(1) {
            Ok(storage) => storage,
            Err(_) => {
                return Err(reject(reason, ReplacementOwnerExitFanoutRejection::Storage));
            }
        };
        destinations.push(storage);
    }

    if take_replacement_owner_exit_fanout_storage_fault(
        ReplacementOwnerExitFanoutStorageFault::Cohorts,
    ) {
        return Err(reject(reason, ReplacementOwnerExitFanoutRejection::Storage));
    }
    let mut cohorts = Vec::new();
    if cohorts
        .try_reserve_exact(destination_arities.len())
        .is_err()
        || cohorts.capacity() != destination_arities.len()
    {
        return Err(reject(reason, ReplacementOwnerExitFanoutRejection::Storage));
    }

    // All fallible work ends above this line. Clone only the sealed owner and
    // move the original into the final preallocated one-role destination.
    let mut source = Some(reason);
    let last = destinations.len() - 1;
    for (destination, mut storage) in destinations.into_iter().enumerate() {
        let role = if destination == last {
            source
                .take()
                .expect("the final replacement destination owns the source")
        } else {
            source
                .as_ref()
                .expect("the replacement source lives through the final destination")
                .clone()
        };
        storage.push(role);
        let cohort = OwnedTermCohort::from_preallocated(storage)
            .expect("one preallocated role from one sealed owner is one cohort");
        cohorts.push(cohort);
    }
    debug_assert!(source.is_none());
    debug_assert_eq!(cohorts.len(), destination_arities.len());
    Ok(OwnedTermFanout {
        cohorts: cohorts.into_boxed_slice(),
    })
}

pub(super) enum ProcessOwnedTermProjection {
    Inline(Result<OwnedTerm, PortableImmediateRejection>),
    Compound,
}

pub(super) enum ProcessOwnedTermCohortProjection {
    Inline(OwnedTerm),
    Compound,
}

impl ProcessTermScope<'_> {
    /// Detach one mailbox payload and its optional live trace label together.
    ///
    /// The two-root form is one Fragment graph, so aliases and lease loci
    /// shared by the payload and label remain shared. The source heap and both
    /// source words remain valid after this read-only operation. The returned
    /// owner is move-only and carries no source heap or root authority.
    ///
    /// # Errors
    ///
    /// Returns the exact term-domain, source-root, allocation, representation,
    /// structural, or Fragment publication rejection.
    pub fn detach_message_root_batch(
        &mut self,
        lease: &SchedulerTermLease,
        payload: ExecutionWord,
        live_label: Option<ExecutionWord>,
        io_reply_tag: &AtomIndex,
    ) -> Result<ProcessDetachedMessageRootBatch, RegionSetFragmentDetachRejection> {
        let commit = self.region.owner_mut().detach_process_message_root_batch(
            lease,
            payload,
            live_label,
            io_reply_tag,
        )?;
        Ok(ProcessDetachedMessageRootBatch { commit })
    }

    /// Detach one exact process-owned value into immutable ownership.
    ///
    /// Canonical atom, small, nil, and empty tuple leaves become portable values. A
    /// compound source uses the RegionSet root-batch detach and complete
    /// immutable publication path. Neither branch exposes the source word,
    /// heap owner, Fragment coordinate, or a legacy term representation.
    ///
    /// # Errors
    ///
    /// Returns a typed source, projection, portable-immediate, Fragment,
    /// publication, or exact-cardinality failure. Every failure leaves the
    /// source heap and source value valid.
    pub fn detach_owned_term(
        &mut self,
        lease: &SchedulerTermLease,
        root: ExecutionWord,
    ) -> Result<OwnedTerm, ProcessOwnedTermDetachFailure> {
        let projection = self
            .region
            .with_term_ref(root, |term| {
                if let Some(value) = term.as_small() {
                    return Ok(ProcessOwnedTermProjection::Inline(
                        OwnedTerm::portable_small(value),
                    ));
                }
                if let Some(atom) = term.as_atom()? {
                    return Ok(ProcessOwnedTermProjection::Inline(Ok(
                        OwnedTerm::portable_atom(atom),
                    )));
                }
                if term.is_nil() {
                    return Ok(ProcessOwnedTermProjection::Inline(Ok(
                        OwnedTerm::portable_nil(),
                    )));
                }
                if term.tuple_arity()? == Some(0) {
                    return Ok(ProcessOwnedTermProjection::Inline(Ok(
                        OwnedTerm::portable_empty_tuple(),
                    )));
                }
                Ok(ProcessOwnedTermProjection::Compound)
            })
            .map_err(ProcessOwnedTermDetachFailure::Source)?
            .map_err(ProcessOwnedTermDetachFailure::Projection)?;
        match projection {
            ProcessOwnedTermProjection::Inline(owned) => {
                owned.map_err(ProcessOwnedTermDetachFailure::PortableImmediate)
            }
            ProcessOwnedTermProjection::Compound => {
                let detached = self
                    .region
                    .owner_mut()
                    .detach_fragment_root_batch(lease, &[root])
                    .map_err(ProcessOwnedTermDetachFailure::Fragment)?;
                let roots = detached
                    .fragment
                    .into_owned_roots()
                    .map_err(ProcessOwnedTermDetachFailure::Publication)?;
                let mut terms = roots.into_terms();
                let observed = terms.len();
                if observed != 1 {
                    return Err(ProcessOwnedTermDetachFailure::RootCardinality { observed });
                }
                terms
                    .next()
                    .ok_or(ProcessOwnedTermDetachFailure::RootCardinality { observed })
            }
        }
    }

    /// Detach one exact process-owned value into a move-only result.
    ///
    /// Classification, immediate minting, unique Fragment construction, and
    /// exact-one root selection remain below this process scope. No raw word,
    /// storage coordinate, or shared owner crosses the boundary.
    ///
    /// # Errors
    ///
    /// Returns a typed detach rejection if the lease, source, or immutable
    /// destination preparation cannot be admitted.
    pub fn detach_term(
        &mut self,
        lease: &SchedulerTermLease,
        root: ExecutionWord,
    ) -> Result<DetachedTerm, ProcessDetachedTermDetachFailure> {
        self.region
            .owner_mut()
            .detach_term(lease, root)
            .map_err(ProcessDetachedTermDetachFailure::Detach)
    }

    /// Detach one tuple child without exposing its execution word.
    ///
    /// Projection and immutable detachment remain inside this exact process
    /// scope. The caller receives only the move-only child owner; neither the
    /// intermediate word nor a pin can cross the authority boundary.
    ///
    /// # Errors
    ///
    /// Returns a typed projection, tuple-shape, or immutable-detach failure.
    /// Every failure leaves the tuple and its child rooted in the source
    /// process.
    pub fn detach_owned_tuple_element(
        &mut self,
        lease: &SchedulerTermLease,
        tuple: ExecutionWord,
        index: usize,
    ) -> Result<OwnedTerm, ProcessOwnedTupleElementDetachFailure> {
        let mut child = self.nil();
        if !self
            .project_tuple_element_into(tuple, index, &mut child)
            .map_err(ProcessOwnedTupleElementDetachFailure::Projection)?
        {
            return Err(ProcessOwnedTupleElementDetachFailure::NotTuple);
        }
        self.detach_owned_term(lease, child)
            .map_err(ProcessOwnedTupleElementDetachFailure::Detach)
    }

    /// Classify every root of a cohort, reserving exact output scratch before
    /// any compound detach begins.
    fn project_cohort_roots(
        &mut self,
        roots: &[ExecutionWord],
    ) -> Result<CohortRootProjection, ProcessOwnedTermCohortDetachFailure> {
        if roots.is_empty() {
            return Err(ProcessOwnedTermCohortDetachFailure::Empty);
        }
        let root_count = roots.len();
        let mut roles = Vec::new();
        roles
            .try_reserve_exact(root_count)
            .map_err(|_| ProcessOwnedTermCohortDetachFailure::Scratch)?;
        let mut compound_roots = Vec::new();
        compound_roots
            .try_reserve_exact(root_count)
            .map_err(|_| ProcessOwnedTermCohortDetachFailure::Scratch)?;
        let outputs = OwnedTermCohort::reserve_exact_storage(root_count)
            .map_err(ProcessOwnedTermCohortDetachFailure::Cohort)?;
        for (index, root) in roots.iter().copied().enumerate() {
            let projection = self
                .region
                .with_term_ref(root, |term| {
                    if let Some(value) = term.as_small() {
                        return OwnedTerm::portable_small(value)
                            .map(ProcessOwnedTermCohortProjection::Inline)
                            .map_err(|rejection| {
                                ProcessOwnedTermCohortDetachFailure::PortableImmediate {
                                    index,
                                    rejection,
                                }
                            });
                    }
                    if let Some(atom) = term.as_atom().map_err(|rejection| {
                        ProcessOwnedTermCohortDetachFailure::Projection { index, rejection }
                    })? {
                        return Ok(ProcessOwnedTermCohortProjection::Inline(
                            OwnedTerm::portable_atom(atom),
                        ));
                    }
                    if term.is_nil() {
                        return Ok(ProcessOwnedTermCohortProjection::Inline(
                            OwnedTerm::portable_nil(),
                        ));
                    }
                    if term.tuple_arity().map_err(|rejection| {
                        ProcessOwnedTermCohortDetachFailure::Projection { index, rejection }
                    })? == Some(0)
                    {
                        return Ok(ProcessOwnedTermCohortProjection::Inline(
                            OwnedTerm::portable_empty_tuple(),
                        ));
                    }
                    Ok(ProcessOwnedTermCohortProjection::Compound)
                })
                .map_err(|rejection| ProcessOwnedTermCohortDetachFailure::Source {
                    index,
                    rejection,
                })??;
            if matches!(projection, ProcessOwnedTermCohortProjection::Compound) {
                compound_roots.push(root);
            }
            roles.push(projection);
        }
        Ok(CohortRootProjection {
            roles,
            compound_roots,
            outputs,
        })
    }

    /// Preadmit one exact ordered cohort for bounded immutable detachment.
    #[doc(hidden)]
    pub fn start_owned_term_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
    ) -> Result<ProcessOwnedTermCohortDetachSession, ProcessOwnedTermCohortDetachFailure> {
        self.start_owned_term_cohort_detach_inner(lease, roots, false)
    }

    /// Preadmit the original write cohort with OTP's forced literal copy.
    ///
    /// # Errors
    /// Returns the original cohort projection or detach admission rejection.
    #[doc(hidden)]
    pub fn start_persistent_term_write_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
    ) -> Result<ProcessOwnedTermCohortDetachSession, ProcessOwnedTermCohortDetachFailure> {
        self.start_owned_term_cohort_detach_inner(lease, roots, true)
    }

    fn start_owned_term_cohort_detach_inner(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        copy_literals: bool,
    ) -> Result<ProcessOwnedTermCohortDetachSession, ProcessOwnedTermCohortDetachFailure> {
        let CohortRootProjection {
            roles,
            compound_roots,
            outputs,
        } = self.project_cohort_roots(roots)?;
        let compound_count = compound_roots.len();
        let detach = if compound_roots.is_empty() {
            None
        } else {
            let detach = if copy_literals {
                self.region
                    .owner()
                    .start_persistent_term_root_batch_detach(lease, compound_roots)
            } else {
                self.region
                    .owner()
                    .start_fragment_root_batch_detach(lease, compound_roots)
            };
            Some(detach.map_err(ProcessOwnedTermCohortDetachFailure::Fragment)?)
        };
        Ok(ProcessOwnedTermCohortDetachSession {
            roles,
            outputs,
            compound_count,
            detach,
        })
    }

    /// Advance at most one charged unit of a bounded cohort detach.
    #[doc(hidden)]
    pub fn advance_owned_term_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut ProcessOwnedTermCohortDetachSession,
    ) -> Result<ProcessOwnedTermCohortDetachProgress, ProcessOwnedTermCohortDetachFailure> {
        let Some(detach) = &mut session.detach else {
            return Ok(ProcessOwnedTermCohortDetachProgress::Ready { work_charged: 0 });
        };
        self.region
            .owner()
            .advance_fragment_root_batch_detach(lease, detach)
            .map(|progress| match progress {
                RegionSetFragmentDetachProgress::Pending { work_charged } => {
                    ProcessOwnedTermCohortDetachProgress::Pending { work_charged }
                }
                RegionSetFragmentDetachProgress::NeedCapacity { work_charged, need } => {
                    ProcessOwnedTermCohortDetachProgress::NeedCapacity { work_charged, need }
                }
                RegionSetFragmentDetachProgress::NeedResidentSemanticRoot {
                    work_charged,
                    need,
                    placeholder_prepared,
                } => ProcessOwnedTermCohortDetachProgress::NeedResidentSemanticRoot {
                    work_charged,
                    need,
                    placeholder_prepared,
                },
                RegionSetFragmentDetachProgress::NeedEntryAllocation { work_charged } => {
                    ProcessOwnedTermCohortDetachProgress::NeedEntryAllocation { work_charged }
                }
                RegionSetFragmentDetachProgress::Ready { work_charged } => {
                    ProcessOwnedTermCohortDetachProgress::Ready { work_charged }
                }
            })
            .map_err(ProcessOwnedTermCohortDetachFailure::Fragment)
    }

    /// Reserve the unchanged lower capacity Need without advancing it.
    #[doc(hidden)]
    pub fn reserve_owned_term_cohort_detach_capacity(
        &mut self,
        session: &mut ProcessOwnedTermCohortDetachSession,
        need: RegionSetFragmentDetachCapacityNeed,
    ) -> Result<(), ProcessOwnedTermCohortDetachFailure> {
        let detach =
            session
                .detach
                .as_mut()
                .ok_or(ProcessOwnedTermCohortDetachFailure::Fragment(
                    RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                ))?;
        self.region
            .owner()
            .try_reserve_fragment_root_batch_detach_capacity(detach, need)
            .map_err(ProcessOwnedTermCohortDetachFailure::Fragment)
    }

    /// Add one nil placeholder for an unchanged resident semantic Need.
    #[doc(hidden)]
    pub fn prepare_owned_term_cohort_detach_semantic_root(
        &mut self,
        session: &mut ProcessOwnedTermCohortDetachSession,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), ProcessOwnedTermCohortDetachFailure> {
        let detach =
            session
                .detach
                .as_mut()
                .ok_or(ProcessOwnedTermCohortDetachFailure::Fragment(
                    RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                ))?;
        self.region
            .owner()
            .prepare_fragment_root_batch_detach_semantic_root(detach, need)
            .map_err(ProcessOwnedTermCohortDetachFailure::Fragment)
    }

    /// Fill and bind one already inventoried resident semantic placeholder.
    #[doc(hidden)]
    pub fn fulfill_owned_term_cohort_detach_semantic_root(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut ProcessOwnedTermCohortDetachSession,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), ProcessOwnedTermCohortDetachFailure> {
        let detach =
            session
                .detach
                .as_mut()
                .ok_or(ProcessOwnedTermCohortDetachFailure::Fragment(
                    RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                ))?;
        self.region
            .owner()
            .fulfill_fragment_root_batch_detach_semantic_root(lease, detach, need)
            .map_err(ProcessOwnedTermCohortDetachFailure::Fragment)
    }

    /// Rebind every source-relative receipt after a complete collection.
    #[doc(hidden)]
    pub fn refresh_owned_term_cohort_detach_after_collection(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut ProcessOwnedTermCohortDetachSession,
    ) -> Result<usize, ProcessOwnedTermCohortDetachFailure> {
        let Some(detach) = &mut session.detach else {
            return Ok(0);
        };
        self.region
            .owner()
            .refresh_fragment_root_batch_detach_after_collection(lease, detach)
            .map_err(ProcessOwnedTermCohortDetachFailure::Fragment)
    }

    /// Consume one ready lower transaction into its exact ordered cohort.
    #[doc(hidden)]
    pub fn finish_owned_term_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        session: ProcessOwnedTermCohortDetachSession,
    ) -> Result<OwnedTermCohort, ProcessOwnedTermCohortDetachFailure> {
        let ProcessOwnedTermCohortDetachSession {
            roles,
            mut outputs,
            compound_count,
            detach,
        } = session;
        let mut compounds = match detach {
            None if compound_count == 0 => None,
            None => {
                return Err(ProcessOwnedTermCohortDetachFailure::RootCardinality {
                    expected: compound_count,
                    observed: 0,
                });
            }
            Some(detach) => {
                let detached = self
                    .region
                    .owner_mut()
                    .finish_fragment_root_batch_detach(lease, detach)
                    .map_err(ProcessOwnedTermCohortDetachFailure::Fragment)?;
                let group = detached
                    .fragment
                    .into_owned_roots()
                    .map_err(ProcessOwnedTermCohortDetachFailure::Publication)?;
                let observed = group.len();
                if observed != compound_count {
                    return Err(ProcessOwnedTermCohortDetachFailure::RootCardinality {
                        expected: compound_count,
                        observed,
                    });
                }
                Some(group.into_terms())
            }
        };
        for role in roles {
            outputs.push(match role {
                ProcessOwnedTermCohortProjection::Inline(owned) => owned,
                ProcessOwnedTermCohortProjection::Compound => compounds
                    .as_mut()
                    .and_then(Iterator::next)
                    .ok_or(ProcessOwnedTermCohortDetachFailure::RootCardinality {
                        expected: compound_count,
                        observed: 0,
                    })?,
            });
        }
        if compounds
            .as_mut()
            .is_some_and(|terms| terms.next().is_some())
        {
            return Err(ProcessOwnedTermCohortDetachFailure::RootCardinality {
                expected: compound_count,
                observed: compound_count.saturating_add(1),
            });
        }
        OwnedTermCohort::from_preallocated(outputs)
            .map_err(ProcessOwnedTermCohortDetachFailure::Cohort)
    }

    /// Detach one ordered process-owned cohort into immutable ownership.
    ///
    /// Inline atom, small, and nil roles remain portable. Every compound role
    /// is copied by one RegionSet root-batch detach and therefore retains one
    /// shared Fragment backing and cross-role aliases. Projection and exact
    /// output scratch are prepared before the compound detach begins. No
    /// source word, heap owner, or Fragment coordinate is exposed.
    ///
    /// # Errors
    ///
    /// Returns the exact empty, scratch, source, projection, portable,
    /// Fragment, publication, cardinality, or final-cohort rejection. Every
    /// failure leaves the source heap and every source value valid.
    pub fn detach_owned_term_cohort(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
    ) -> Result<OwnedTermCohort, ProcessOwnedTermCohortDetachFailure> {
        let CohortRootProjection {
            roles,
            compound_roots,
            mut outputs,
        } = self.project_cohort_roots(roots)?;
        let expected = compound_roots.len();
        let mut compounds = if compound_roots.is_empty() {
            None
        } else {
            let detached = self
                .region
                .owner_mut()
                .detach_fragment_root_batch(lease, &compound_roots)
                .map_err(ProcessOwnedTermCohortDetachFailure::Fragment)?;
            let group = detached
                .fragment
                .into_owned_roots()
                .map_err(ProcessOwnedTermCohortDetachFailure::Publication)?;
            let observed = group.len();
            if observed != expected {
                return Err(ProcessOwnedTermCohortDetachFailure::RootCardinality {
                    expected,
                    observed,
                });
            }
            Some(group.into_terms())
        };
        for role in roles {
            let owned = match role {
                ProcessOwnedTermCohortProjection::Inline(owned) => owned,
                ProcessOwnedTermCohortProjection::Compound => compounds
                    .as_mut()
                    .and_then(Iterator::next)
                    .ok_or(ProcessOwnedTermCohortDetachFailure::RootCardinality {
                        expected,
                        observed: 0,
                    })?,
            };
            outputs.push(owned);
        }
        if compounds
            .as_mut()
            .is_some_and(|terms| terms.next().is_some())
        {
            return Err(ProcessOwnedTermCohortDetachFailure::RootCardinality {
                expected,
                observed: expected.saturating_add(1),
            });
        }
        OwnedTermCohort::from_preallocated(outputs)
            .map_err(ProcessOwnedTermCohortDetachFailure::Cohort)
    }

    /// Detach ordered source roles once into preallocated destination cohorts.
    /// Earlier destinations clone their immutable owners; the final destination
    /// consumes its selected original roles.
    ///
    /// Each destination arity selects the prefix `roots[..arity]`. This makes
    /// `[reason, trace_label]` serve reason-only and reason-plus-trace exit
    /// destinations without a second source detach. Repeated roots remain
    /// distinct semantic roles. Destination order is caller-defined and is
    /// preserved by [`OwnedTermFanout::into_cohorts`].
    ///
    /// Every destination vector and the outer fanout vector are reserved
    /// before the source cohort detaches. Any error leaves every source word
    /// valid and publishes no destination carrier.
    ///
    /// # Panics
    ///
    /// Panics if internal destination storage contradicts the admitted
    /// nonempty destination census.
    ///
    /// # Errors
    ///
    /// Returns an empty-source, empty-destination, arity, scratch, source
    /// detach, or cohort validation failure.
    pub fn detach_owned_term_fanout(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        destination_arities: &[core::num::NonZeroUsize],
    ) -> Result<OwnedTermFanout, ProcessOwnedTermFanoutDetachFailure> {
        if roots.is_empty() {
            return Err(ProcessOwnedTermFanoutDetachFailure::EmptySources);
        }
        if destination_arities.is_empty() {
            return Err(ProcessOwnedTermFanoutDetachFailure::EmptyDestinations);
        }

        let mut destinations = Vec::new();
        destinations
            .try_reserve_exact(destination_arities.len())
            .map_err(|_| ProcessOwnedTermFanoutDetachFailure::Scratch)?;
        if destinations.capacity() != destination_arities.len() {
            return Err(ProcessOwnedTermFanoutDetachFailure::Scratch);
        }
        for (destination, arity) in destination_arities.iter().copied().enumerate() {
            let requested = arity.get();
            if requested > roots.len() {
                return Err(ProcessOwnedTermFanoutDetachFailure::DestinationArity {
                    destination,
                    requested,
                    available: roots.len(),
                });
            }
            let storage =
                OwnedTermCohort::reserve_exact_storage(requested).map_err(|rejection| {
                    ProcessOwnedTermFanoutDetachFailure::Cohort {
                        destination,
                        rejection,
                    }
                })?;
            destinations.push(storage);
        }

        let mut cohorts = Vec::new();
        cohorts
            .try_reserve_exact(destination_arities.len())
            .map_err(|_| ProcessOwnedTermFanoutDetachFailure::Scratch)?;
        if cohorts.capacity() != destination_arities.len() {
            return Err(ProcessOwnedTermFanoutDetachFailure::Scratch);
        }

        let source = self
            .detach_owned_term_cohort(lease, roots)
            .map_err(ProcessOwnedTermFanoutDetachFailure::Detach)?
            .into_exact_terms();
        let seal = |destination, storage| {
            OwnedTermCohort::from_preallocated(storage).map_err(|rejection| {
                ProcessOwnedTermFanoutDetachFailure::Cohort {
                    destination,
                    rejection,
                }
            })
        };
        let mut destinations = destination_arities
            .iter()
            .copied()
            .zip(destinations)
            .enumerate();
        let (last_destination, (last_arity, mut last_storage)) = destinations
            .next_back()
            .expect("nonempty destination census was admitted");
        for (destination, (arity, mut storage)) in destinations {
            storage.extend(source[..arity.get()].iter().cloned());
            cohorts.push(seal(destination, storage)?);
        }
        // Keep any unused suffix until the operation retires its source roles.
        let mut source = source.into_iter();
        last_storage.extend(source.by_ref().take(last_arity.get()));
        cohorts.push(seal(last_destination, last_storage)?);
        debug_assert_eq!(cohorts.len(), destination_arities.len());
        Ok(OwnedTermFanout {
            cohorts: cohorts.into_boxed_slice(),
        })
    }
}

/// Source-resident scalar classification for one selected I/O reply body.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessDetachedIoReplyShape {
    /// The body is an integer strictly greater than zero.
    PositiveInteger,
    /// The body is every other valid BEAM value.
    Other,
}

impl ProcessDetachedMessageRootBatch {
    /// Borrow the same-VM Internal ReplyAs identity, when classified.
    #[must_use]
    pub fn io_reply_as(&self) -> Option<&dreamvm_term::Ref> {
        self.commit.io_reply_as()
    }

    /// Consume a classified io reply into its sole selected detached value.
    #[must_use]
    pub fn into_selected_reply(
        self,
    ) -> Option<(
        dreamvm_term::Ref,
        DetachedTerm,
        ProcessDetachedIoReplyShape,
        Option<RegionSetFragmentDetachReport>,
    )> {
        self.commit
            .into_selected_reply()
            .map(|(reply_as, detached, positive_integer, report)| {
                let shape = if positive_integer {
                    ProcessDetachedIoReplyShape::PositiveInteger
                } else {
                    ProcessDetachedIoReplyShape::Other
                };
                (reply_as, detached, shape, report)
            })
    }

    /// Consume the whole typed Payload and SeqTraceLabel cohort for ordinary
    /// mailbox installation.
    #[must_use]
    pub fn into_mailbox(self) -> RegionSetDetachedMailboxCohort {
        self.commit.into_mailbox()
    }
}
