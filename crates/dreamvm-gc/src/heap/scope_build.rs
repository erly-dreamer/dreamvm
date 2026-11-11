//! Term, cons, tuple, record and writable-binary builds in a process scope.

use super::*;

/// Preparation failure before one writable-binary purpose transaction.
#[derive(Debug)]
#[doc(hidden)]
pub enum ProcessRegionWritableAppendPreparationFailure<InventoryError> {
    /// The original heap retains an encode read claim; the payload is untouched.
    EncodeFenced,
    /// The scheduler lease does not name the destination process domain.
    TermDomain(TermDomainClockRejection),
    /// The caller's exact complete-root inventory rejected.
    Inventory(InventoryError),
    /// Exact root scratch could not be allocated.
    RootScratchAllocationFailure,
    /// The source ordinal is outside the complete root inventory.
    SourceOrdinal,
    /// The caller did not retain a writable payload for this attempt.
    MissingPayload,
}

/// Source-conserving prepublication writable-append failure.
#[doc(hidden)]
pub struct ProcessRegionWritableAppendFailure {
    /// Exact unconsumed tail for retry or terminal retirement.
    pub tail: OwnedBitstringBytes,
    /// Typed lower rejection before any root or heap-policy mutation.
    pub rejection: RegionSetWritableAppendRejection,
}

impl core::fmt::Debug for ProcessRegionWritableAppendFailure {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ProcessRegionWritableAppendFailure")
            .field("rejection", &self.rejection)
            .finish_non_exhaustive()
    }
}

/// Why one zero-root off-VM build could not publish immutable ownership.
///
/// `Owner`, `RootMap`, `Preparation`, and `Build` precede the temporary owner
/// swap, so the caller may retry from its retained semantic source. `Detach`
/// and `Publication` follow that swap and are terminal. The temporary owner
/// never contains caller roots or arbitrary resource hooks, and no owner,
/// word, or root identity escapes this purpose transaction.
#[derive(Debug)]
#[doc(hidden)]
pub enum OffVmOwnedTermBuildFailure<ResolveError> {
    /// A fresh private RegionSet owner could not be created.
    Owner(RegionSetOwnerBuildRejection),
    /// The exact empty root map could not be represented.
    RootMap(TermBuildRootMapRejection),
    /// Semantic qualification or empty-inventory preparation rejected.
    Preparation(ProcessRegionTermBuildPreparationFailure<core::convert::Infallible, ResolveError>),
    /// Construction rejected before the temporary owner swap.
    Build(RegionSetTermBuildRejection),
    /// The committed temporary result could not detach.
    Detach(RegionSetDetachedTermDetachRejection),
    /// The detached result could not publish immutable ownership.
    Publication(OwnedTermPublicationRejection),
}

/// Failure while constructing a detached reply outside its source process.
///
/// The source heap and its original execution roots never become the build
/// destination. Even a destination commit or detach failure leaves those
/// original roots available to the request owner.
#[derive(Debug)]
#[doc(hidden)]
pub enum ProcessDetachedReplyBuildFailure<ResolveError> {
    /// The lease does not qualify the original source owner.
    TermDomain(TermDomainClockRejection),
    /// Original transient pins are stale, foreign, or need scratch storage.
    Pins(RegionSetPinnedTermBatchRejection),
    /// The exact ordered source cohort could not detach.
    Sources(ProcessOwnedTermCohortDetachFailure),
    /// The private reply owner could not be allocated.
    Owner(RegionSetOwnerBuildRejection),
    /// Original owned roles or the same enclosing plan could not prepare.
    Preparation(
        ProcessRegionOwnedTermTermBuildPreparationFailure<core::convert::Infallible, ResolveError>,
    ),
    /// The private destination rejected the prepared build.
    Build(RegionSetFragmentInstallFailure),
    /// The private result could not detach.
    Detach {
        /// Exact private-result rejection.
        failure: ProcessDetachedTermDetachFailure,
        /// Contained retirement observed by the completed private install.
        retirement_incident: bool,
    },
}

/// Source-conserving failure from one off-VM owned-role semantic build.
///
/// A retry carries the exact role vector and unconsumed plan. A fatal result
/// follows the private owner swap, so replay would duplicate that transition.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "failure returns the unconsumed plan without allocating"
)]
pub enum OffVmRecoverableOwnedTermBuildFailure {
    /// The private build rejected before publication.
    Retry {
        /// Exact canonical roles in their original order.
        owned: Vec<OwnedTerm>,
        /// Exact enclosing semantic plan.
        plan: PreparedTermBuildPlan,
    },
    /// The private owner committed before detach or publication rejected.
    Fatal {
        /// Whether retiring the committed retry copies observed a panic.
        retirement_incident: bool,
    },
}

/// Recoverable off-VM build failure with exact preparation classification.
#[doc(hidden)]
pub struct OffVmQualifiedOwnedTermBuildFailure<ResolveError> {
    /// Existing source-conserving or postcommit build outcome.
    pub outcome: OffVmRecoverableOwnedTermBuildFailure,
    /// Exact rejection before owner publication, when preparation rejected.
    pub preparation: Option<
        ProcessRegionOwnedTermTermBuildPreparationFailure<core::convert::Infallible, ResolveError>,
    >,
}

impl<ResolveError> OffVmOwnedTermBuildFailure<ResolveError> {
    /// Whether retry would replay a committed temporary-owner transition.
    #[must_use]
    pub fn is_postcommit(&self) -> bool {
        matches!(self, Self::Detach(_) | Self::Publication(_))
    }
}

/// Why one recoverable owned-role build could not publish an immutable result.
///
/// `Install` is prepublication and returns the exact original recipe. The
/// remaining variants follow the sole resident-owner swap and are fatal
/// settlement failures; retry would replay a committed heap transition.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "failure returns the unconsumed plan without allocating"
)]
pub enum ProcessRecoverableOwnedTermBuildFailure {
    /// Destination installation rejected before publication.
    Install {
        /// Exact caller-owned roles in original order.
        owned: Vec<OwnedTerm>,
        /// Exact unconsumed enclosing semantic plan.
        plan: PreparedTermBuildPlan,
        /// Typed destination rejection from the cloned preparation.
        failure: RegionSetFragmentInstallFailure,
    },
    /// The committed resident result could not detach.
    Detach {
        /// Exact detach rejection after resident installation committed.
        failure: RegionSetDetachedTermDetachRejection,
        /// Whether retirement reported a contained destructor panic.
        retirement_incident: bool,
    },
    /// The detached unique result could not publish immutable ownership.
    Publication {
        /// Exact immutable-owner publication rejection.
        failure: OwnedTermPublicationRejection,
        /// Whether retirement reported a contained destructor panic.
        retirement_incident: bool,
    },
}

/// Prepublication failure of one recoverable owned-role resident install.
///
/// The exact immutable source roles and semantic plan remain caller-owned so
/// an outer durable event can restore its original front without rebuilding
/// or replaying any source hook.
#[doc(hidden)]
pub struct ProcessRecoverableOwnedTermInstallFailure {
    /// Exact caller-owned roles in their original order.
    pub owned: Vec<OwnedTerm>,
    /// Exact unconsumed enclosing semantic plan.
    pub plan: PreparedTermBuildPlan,
    /// Typed destination rejection before the resident owner swap.
    pub failure: RegionSetFragmentInstallFailure,
}

impl core::fmt::Debug for ProcessRecoverableOwnedTermBuildFailure {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Install { owned, failure, .. } => formatter
                .debug_struct("Install")
                .field("owned_count", &owned.len())
                .field("failure", failure)
                .finish_non_exhaustive(),
            Self::Detach {
                failure,
                retirement_incident,
            } => formatter
                .debug_struct("Detach")
                .field("failure", failure)
                .field("retirement_incident", retirement_incident)
                .finish(),
            Self::Publication {
                failure,
                retirement_incident,
            } => formatter
                .debug_struct("Publication")
                .field("failure", failure)
                .field("retirement_incident", retirement_incident)
                .finish(),
        }
    }
}

impl ProcessTermScope<'_> {
    /// Construct a reply without installing its result in the source heap.
    ///
    /// Original pins qualify against this exact publication, then detach as
    /// one ordered cohort. The existing owned-role build installs the same
    /// semantic plan in a private owner with an empty execution inventory.
    /// Only its detached result escapes; the source's roots, capacities and
    /// allocation counters are unchanged. The request owner remains responsible
    /// for the original one-shot reply publication and source retirement.
    ///
    /// # Errors
    ///
    /// Returns the exact source qualification, cohort detach, private owner,
    /// preparation, installation or result-detach rejection. No failure commits
    /// a build to the source process or consumes its original execution roots.
    #[doc(hidden)]
    pub fn build_detached_reply_with_pins<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        plan: PreparedTermBuildPlan,
        pins: Vec<RegionSetPinnedTerm>,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        retirement: &mut Option<ProcessOwnedTermCohortDetachCancellation>,
    ) -> Result<(DetachedTerm, bool), ProcessDetachedReplyBuildFailure<ResolveError>> {
        assert!(
            retirement.is_none(),
            "one build owns one detach cancellation"
        );
        use ProcessDetachedReplyBuildFailure as Failure;
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(Failure::TermDomain)?;
        let roots = self
            .region
            .owner()
            .combine_complete_roots_and_pins(&identity, 0, core::iter::empty(), pins)
            .map_err(Failure::Pins)?;
        let sources = if roots.is_empty() {
            Vec::new()
        } else {
            self.detach_owned_term_cohort(lease, &roots, retirement)
                .result
                .map_err(Failure::Sources)?
                .into_exact_terms()
        };
        let mut reply_heap = ProcessHeap::new_in_term_domain(lease).map_err(Failure::Owner)?;
        let mut literal_area_admissions = ProcessLiteralAreaAdmissionCustody::default();
        let detached = reply_heap.with_term_scope(|mut destination| {
            let mut result = destination.nil();
            let commit = destination
                .prepare_same_vm_owned_term_term_build(
                    lease,
                    sources,
                    plan,
                    resolve_atom,
                    |_admission| Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0)),
                )
                .map_err(Failure::Preparation)?
                .install()
                .map_err(Failure::Build)?;
            let (mut built, _objects, _words, incident) = commit.into_parts();
            literal_area_admissions = built.take_literal_area_admission_custody();
            built.publish_into(&mut result);
            let detached = destination
                .detach_term(lease, result, retirement)
                .result
                .map_err(|failure| Failure::Detach {
                    failure,
                    retirement_incident: incident,
                })?;
            Ok((detached, incident))
        });
        drop(reply_heap);
        drop(literal_area_admissions);
        detached
    }

    /// Prepare one complete-root active-writable append transaction.
    ///
    /// Root admission and exact scratch allocation finish before this method
    /// consumes `tail`. A preparation failure therefore leaves the caller's
    /// move-only payload available for an unchanged-IP retry.
    #[doc(hidden)]
    pub fn prepare_active_writable_append<'heap, 'roots, InventoryError>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        source_root_ordinal: usize,
        tail: &mut Option<OwnedBitstringBytes>,
        mode: RegionSetWritableAppendMode,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionWritableAppendInstaller<'heap, 'roots>,
        ProcessRegionWritableAppendPreparationFailure<InventoryError>,
    > {
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionWritableAppendPreparationFailure::TermDomain)?;
        if self.is_encode_fenced() {
            return Err(ProcessRegionWritableAppendPreparationFailure::EncodeFenced);
        }
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let roots = build(&mut admission)
            .map_err(ProcessRegionWritableAppendPreparationFailure::Inventory)?;
        drop(admission);
        if source_root_ordinal >= roots.len() {
            return Err(ProcessRegionWritableAppendPreparationFailure::SourceOrdinal);
        }
        let root_words = exact_root_scratch(roots.len(), roots.iter())
            .ok_or(ProcessRegionWritableAppendPreparationFailure::RootScratchAllocationFailure)?;
        let tail = tail
            .take()
            .ok_or(ProcessRegionWritableAppendPreparationFailure::MissingPayload)?;
        Ok(ProcessRegionWritableAppendInstaller {
            heap: self.reborrow(),
            lease,
            roots,
            root_words: root_words.into_boxed_slice(),
            source_root_ordinal,
            tail,
            mode,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Try a nonmoving append using one exact lexical source pin.
    /// A miss retains the payload for the canonical complete inventory.
    ///
    /// # Errors
    ///
    /// Returns a qualification, allocation or append rejection with the
    /// original payload retained for restoration.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the exact append payload"
    )]
    pub fn try_active_writable_append(
        &mut self,
        lease: &SchedulerTermLease,
        pin: RegionSetPinnedTerm,
        tail: OwnedBitstringBytes,
        mode: RegionSetWritableAppendMode,
    ) -> Result<
        Result<ProcessRegionWritableAppendCommit, OwnedBitstringBytes>,
        ProcessRegionWritableAppendFailure,
    > {
        let reject = |tail, rejection| ProcessRegionWritableAppendFailure { tail, rejection };
        let identity = match self.region.owner().root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(error) => {
                return Err(reject(
                    tail,
                    dreamvm_term::RegionSetWritableAppendRejection::Build(
                        RegionSetTermBuildRejection::TermDomain(error),
                    ),
                ));
            }
        };
        if self.is_encode_fenced() {
            return Err(reject(
                tail,
                dreamvm_term::RegionSetWritableAppendRejection::EncodeFenced,
            ));
        }
        let roots = match self.region.owner().combine_complete_roots_and_pin(
            &identity,
            0,
            core::iter::empty(),
            pin,
        ) {
            Ok(roots) => roots,
            Err(error) => {
                return Err(reject(
                    tail,
                    dreamvm_term::RegionSetWritableAppendRejection::Build(match error {
                        RegionSetPinnedTermBatchRejection::Allocation => {
                            RegionSetTermBuildRejection::Allocation
                        }
                        _ => RegionSetTermBuildRejection::OwnerStorageInvariant,
                    }),
                ));
            }
        };
        let base = self.policy.region_set_binary_vheap_base();
        let commit = match self
            .region
            .owner_mut()
            .try_install_nonmoving_active_writable_append(lease, roots, 0, tail, mode, base)
        {
            Ok(Ok(commit)) => commit,
            Ok(Err((_roots, tail))) => return Ok(Err(tail)),
            Err(failure) => return Err(reject(failure.tail, failure.rejection)),
        };
        assert!(commit.rewritten_existing_roots.is_none());
        self.policy
            .account_constructed_words(commit.allocation_words);
        self.policy.settle_region_set_binary_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        Ok(Ok(ProcessRegionWritableAppendCommit {
            built_result: ProcessBuiltTerm {
                fragment_words: 0,
                fragment_span: None,
                cohort_outputs: None,
                literal_area_admissions: None,
                word: commit.exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            copied_bits: commit.copied_bits,
            retirement_incident: commit.retirement_incident,
        }))
    }

    /// Prepare writable append from one already sealed complete rootset.
    ///
    /// The scheduler's typed root inventory uses this object-safe forwarding
    /// seam. The RegionSet transaction independently validates every root
    /// before publication, while this layer preserves the exact mutable slots
    /// for the eventual infallible rewrite.
    #[doc(hidden)]
    pub fn prepare_active_writable_append_from_roots<'heap, 'roots>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        source_root_ordinal: usize,
        tail: &mut Option<OwnedBitstringBytes>,
        mode: RegionSetWritableAppendMode,
        roots: Rootset<'roots>,
    ) -> Result<
        ProcessRegionWritableAppendInstaller<'heap, 'roots>,
        ProcessRegionWritableAppendPreparationFailure<core::convert::Infallible>,
    > {
        self.region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionWritableAppendPreparationFailure::TermDomain)?;
        if self.is_encode_fenced() {
            return Err(ProcessRegionWritableAppendPreparationFailure::EncodeFenced);
        }
        if source_root_ordinal >= roots.len() {
            return Err(ProcessRegionWritableAppendPreparationFailure::SourceOrdinal);
        }
        let root_words = exact_root_scratch(roots.len(), roots.iter())
            .ok_or(ProcessRegionWritableAppendPreparationFailure::RootScratchAllocationFailure)?;
        let tail = tail
            .take()
            .ok_or(ProcessRegionWritableAppendPreparationFailure::MissingPayload)?;
        Ok(ProcessRegionWritableAppendInstaller {
            heap: self.reborrow(),
            lease,
            roots,
            root_words: root_words.into_boxed_slice(),
            source_root_ordinal,
            tail,
            mode,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Fill one already-committed unpublished active-writable suffix.
    ///
    /// Phase one has already installed and rooted `writer`. The process stays
    /// stopped across this allocation-free finish, so success may be followed
    /// directly by destination publication and any rejection is an internal
    /// transaction invariant rather than a retryable BEAM effect.
    #[doc(hidden)]
    pub fn finish_active_writable_tail(
        &mut self,
        writer: ExecutionWord,
        tail_start: u64,
        tail: &OwnedBitstringBytes,
    ) -> Result<(), RegionSetWritableTailFinishRejection> {
        if self.is_encode_fenced() {
            return Err(RegionSetWritableTailFinishRejection::EncodeFenced);
        }
        self.region
            .owner_mut()
            .finish_active_writable_tail(writer, tail_start, tail)
    }

    /// Retire one exact-capacity temporary writer before ordinary publication.
    #[doc(hidden)]
    pub fn finalize_fresh_writable_binary(
        &mut self,
        writer: ExecutionWord,
    ) -> Result<(), RegionSetWritableTailFinishRejection> {
        if self.is_encode_fenced() {
            return Err(RegionSetWritableTailFinishRejection::EncodeFenced);
        }
        self.region
            .owner_mut()
            .finalize_fresh_writable_binary(writer)
    }

    /// Prepare the complete destination inventory for one direct term build.
    ///
    /// The returned move-only transaction owns exact root scratch but no
    /// result word. Its later branded builder callback may link new nodes to
    /// admitted resident values, and its sole terminal installs into one
    /// caller-owned unpublished holder slot.
    ///
    /// # Errors
    ///
    /// Returns a typed preparation failure for semantic-plan qualification,
    /// root inventory construction, root validation, or exact scratch
    /// allocation before heap mutation.
    pub fn prepare_term_build<'heap, 'roots, InventoryError, ResolveError>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        plan: PreparedTermBuildPlan,
        root_map: TermBuildRootMap,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionTermBuilder<'heap, 'roots>,
        ProcessRegionTermBuildPreparationFailure<InventoryError, ResolveError>,
    > {
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionTermBuildPreparationFailure::TermDomain)?;
        let prepared = plan
            .prepare_same_vm_process_term_build(resolve_atom, root_map)
            .map_err(ProcessRegionTermBuildPreparationFailure::Plan)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let roots =
            build(&mut admission).map_err(ProcessRegionTermBuildPreparationFailure::Inventory)?;
        drop(admission);

        let root_words = exact_root_scratch(roots.len(), roots.iter())
            .ok_or(ProcessRegionTermBuildPreparationFailure::RootScratchAllocationFailure)?;
        Ok(ProcessRegionTermBuilder {
            heap: self.reborrow(),
            lease,
            roots,
            root_words: root_words.into_boxed_slice(),
            prepared,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Try a rootless PID before enumerating complete moving roots.
    ///
    /// # Errors
    /// Rejects an ineligible plan, unavailable owner, or invalid PID source.
    #[doc(hidden)]
    pub fn try_rootless_pid_build<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        plan: PreparedTermBuildPlan,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
    ) -> Result<
        ProcessRegionRootlessPidBuildAttempt,
        ProcessRegionRootlessPidBuildFailure<core::convert::Infallible, ResolveError>,
    > {
        use ProcessRegionTermBuildPreparationFailure as Failure;
        if !plan.is_rootless_pid_build() {
            return Err(ProcessRegionRootlessPidBuildFailure::Build(
                RegionSetTermBuildRejection::InvalidBuiltTerm,
            ));
        }
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(Failure::TermDomain)?;
        let prepared = plan
            .prepare_same_vm_process_term_build_with_transient_pins(resolve_atom, 0, 0)
            .map_err(Failure::Plan)?;
        let base = self.policy.region_set_binary_vheap_base();
        match self
            .region
            .owner_mut()
            .try_install_prepared_rootless_pid_build(lease, prepared, base)
        {
            Ok(Ok(commit)) => {
                debug_assert!(commit.rewritten_existing_roots.is_none());
                debug_assert_eq!(
                    commit.replacement_young_binary_words,
                    base.young_binary_words
                );
                debug_assert_eq!(commit.replacement_old_binary_words, base.old_binary_words);
                self.policy
                    .account_constructed_words(commit.allocation_words);
                self.policy.settle_region_set_binary_usage(
                    commit.replacement_young_binary_words,
                    commit.replacement_old_binary_words,
                );
                Ok(ProcessRegionRootlessPidBuildAttempt::Appended(
                    ProcessBuiltTerm {
                        fragment_words: 0,
                        fragment_span: None,
                        cohort_outputs: None,
                        literal_area_admissions: None,
                        word: commit.exported_root,
                        _thread_bound: core::marker::PhantomData,
                    },
                ))
            }
            Ok(Err(plan)) => Ok(ProcessRegionRootlessPidBuildAttempt::NeedsInventory(
                PreparedProcessRegionRootlessPidBuild { identity, plan },
            )),
            Err((_plan, rejection)) => Err(ProcessRegionRootlessPidBuildFailure::Build(rejection)),
        }
    }

    /// Admit complete roots for an unchanged rootless PID capacity miss.
    ///
    /// # Errors
    /// Rejects stale source publication or inventory and scratch refusal.
    #[doc(hidden)]
    pub fn prepare_rootless_pid_build_with_inventory<'heap, 'roots, InventoryError>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        pending: PreparedProcessRegionRootlessPidBuild,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionTermBuilder<'heap, 'roots>,
        ProcessRegionRootlessPidBuildFailure<InventoryError, core::convert::Infallible>,
    > {
        use ProcessRegionTermBuildPreparationFailure as Failure;
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(Failure::TermDomain)?;
        if !identity.same_publication(&pending.identity) {
            return Err(ProcessRegionRootlessPidBuildFailure::Build(
                RegionSetTermBuildRejection::InvalidBuiltTerm,
            ));
        }
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity.clone());
        let roots = build(&mut admission).map_err(Failure::Inventory)?;
        drop(admission);
        let root_words = self
            .region
            .owner()
            .combine_complete_roots_and_pins(
                &identity,
                roots.len(),
                roots.iter().copied(),
                Vec::new(),
            )
            .map_err(Failure::Pins)?;
        Ok(ProcessRegionTermBuilder {
            heap: self.reborrow(),
            lease,
            roots,
            root_words,
            prepared: pending.plan,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Copy each incoming message edge from an original stopped peer without
    /// intermediate Fragment backing or collection of either owner.
    /// The receiver must root the returned cohort before its body loan ends.
    /// # Errors
    /// Returns domain, source graph, allocation or vacant-tail refusal.
    #[doc(hidden)]
    pub fn with_prepared_resident_message_copy<R>(
        &mut self,
        source: &ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        incoming_message_allocation: Option<dreamvm_term::RegionSetIncomingMessageAllocation>,
        callback: impl for<'loan> FnOnce(Option<ProcessGraphCopyCommitLoan<'loan>>) -> R,
    ) -> Result<R, RegionSetTermBuildRejection> {
        if self.is_encode_fenced() {
            self.region
                .owner()
                .root_scan_identity(lease)
                .map_err(RegionSetTermBuildRejection::TermDomain)?;
            source
                .region
                .owner()
                .root_scan_identity(lease)
                .map_err(RegionSetTermBuildRejection::TermDomain)?;
            return Err(RegionSetTermBuildRejection::EncodeFenced);
        }
        let base = self.policy.region_set_binary_vheap_base();
        let ProcessHeapPolicy {
            committed_allocation_words,
            binary_vheap_policy,
            ..
        } = &mut *self.policy;
        self.region.owner_mut().with_prepared_resident_message_copy(
            source.region.owner(),
            lease,
            roots,
            base,
            incoming_message_allocation,
            |loan| {
                callback(loan.map(|term| ProcessGraphCopyCommitLoan {
                    term,
                    committed_allocation_words,
                    binary_vheap_policy,
                }))
            },
        )
    }

    /// Prepare a fitting send within the original process heap.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "the copy retains its placement and work receipt"
    )]
    pub fn with_prepared_same_owner_message_copy<R>(
        &mut self,
        lease: &SchedulerTermLease,
        root: ExecutionWord,
        incoming: Option<dreamvm_term::RegionSetIncomingMessageAllocation>,
        work_budget: usize,
        work_performed: &mut usize,
        callback: impl for<'loan> FnOnce(Option<ProcessGraphCopyCommitLoan<'loan>>) -> R,
    ) -> Result<R, RegionSetTermBuildRejection> {
        if self.is_encode_fenced() {
            return Err(RegionSetTermBuildRejection::EncodeFenced);
        }
        let base = self.policy.region_set_binary_vheap_base();
        let ProcessHeapPolicy {
            committed_allocation_words,
            binary_vheap_policy,
            ..
        } = &mut *self.policy;
        self.region
            .owner_mut()
            .with_prepared_same_owner_message_copy(
                lease,
                root,
                base,
                incoming,
                work_budget,
                work_performed,
                |loan| {
                    callback(loan.map(|term| ProcessGraphCopyCommitLoan {
                        term,
                        committed_allocation_words,
                        binary_vheap_policy,
                    }))
                },
            )
    }

    /// Prepare one queued message's on-heap to Fragment conversion in its
    /// original owner. Payload literal leaves remain source-qualified and the
    /// optional trace label follows ordinary copy semantics.
    #[doc(hidden)]
    pub fn with_prepared_same_owner_message_conversion<R>(
        &mut self,
        lease: &SchedulerTermLease,
        payload: ExecutionWord,
        label: Option<ExecutionWord>,
        callback: impl for<'loan> FnOnce(ProcessSameOwnerMessageConversionAttempt<'loan>) -> R,
    ) -> Result<R, RegionSetTermBuildRejection> {
        if self.is_encode_fenced() {
            self.region
                .owner()
                .root_scan_identity(lease)
                .map_err(RegionSetTermBuildRejection::TermDomain)?;
            return Err(RegionSetTermBuildRejection::EncodeFenced);
        }
        let base = self.policy.region_set_binary_vheap_base();
        let ProcessHeapPolicy {
            committed_allocation_words,
            binary_vheap_policy,
            ..
        } = &mut *self.policy;
        self.region
            .owner_mut()
            .with_prepared_same_owner_message_conversion(lease, payload, label, base, |attempt| {
                callback(match attempt {
                    dreamvm_term::RegionSetSameOwnerMessageConversionAttempt::Fit(term) => {
                        ProcessSameOwnerMessageConversionAttempt::Fit(ProcessGraphCopyCommitLoan {
                            term,
                            committed_allocation_words,
                            binary_vheap_policy,
                        })
                    }
                    dreamvm_term::RegionSetSameOwnerMessageConversionAttempt::NeedsInventory(
                        term,
                    ) => ProcessSameOwnerMessageConversionAttempt::NeedsInventory(
                        PreparedProcessSameOwnerMessageConversion { term },
                    ),
                })
            })
    }

    /// Install a queue conversion's already expanded miss with complete
    /// process roots. The inventory callback runs only on this capacity miss.
    /// All replacement storage and the attached Fragment span are staged
    /// before the owner and any root slot changes.
    #[doc(hidden)]
    pub fn install_prepared_same_owner_message_conversion_with_inventory<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        pending: PreparedProcessSameOwnerMessageConversion,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, dreamvm_term::TermBuildRootMap),
            InventoryError,
        >,
    ) -> Result<
        ProcessRegionTermBuildCommit,
        ProcessSameOwnerMessageConversionFailure<InventoryError>,
    > {
        if self.is_encode_fenced() {
            return Err(ProcessSameOwnerMessageConversionFailure::Build(
                RegionSetTermBuildRejection::EncodeFenced,
            ));
        }
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(|rejection| {
                ProcessSameOwnerMessageConversionFailure::Build(
                    RegionSetTermBuildRejection::TermDomain(rejection),
                )
            })?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity.clone());
        let (mut roots, root_map) =
            build(&mut admission).map_err(ProcessSameOwnerMessageConversionFailure::Inventory)?;
        drop(admission);
        let complete_root_count = roots.len();
        let root_words = self
            .region
            .owner()
            .combine_complete_roots_and_pins(
                &identity,
                complete_root_count,
                roots.iter().copied(),
                Vec::new(),
            )
            .map_err(ProcessSameOwnerMessageConversionFailure::Roots)?;
        let base = self.policy.region_set_binary_vheap_base();
        let commit = self
            .region
            .owner_mut()
            .install_prepared_same_owner_message_conversion_growing(
                lease,
                root_words,
                root_map,
                base,
                pending.term,
            )
            .map_err(ProcessSameOwnerMessageConversionFailure::Build)?;
        let rewritten = commit
            .rewritten_existing_roots
            .as_ref()
            .expect("a capacity-missed queue copy rewrites its complete roots");
        roots.publish_rewritten(self.region.owner(), lease, rewritten);
        self.policy
            .account_constructed_words(commit.allocation_words);
        self.policy.settle_region_set_binary_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        Ok(ProcessRegionTermBuildCommit {
            built_result: ProcessBuiltTerm {
                fragment_words: commit.fragment_words,
                fragment_span: commit.fragment_span,
                cohort_outputs: commit.cohort_outputs,
                literal_area_admissions: None,
                word: commit.exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            constructed_objects: commit.constructed_objects,
            constructed_words: commit.constructed_words,
            retirement_incident: commit.retirement_incident,
        })
    }

    /// Append one cons into vacant young capacity, if it fits.
    ///
    /// The cell is written and the young length published once, with no root
    /// admission for the operands: a holder word is qualified when it is read.
    /// `Ok(None)` is a capacity miss; nothing changed.
    ///
    /// # Errors
    /// Rejects the interpreter-private non-value sentinel as an element.
    #[doc(hidden)]
    pub fn try_put_list(
        &mut self,
        head: ExecutionWord,
        tail: ExecutionWord,
    ) -> Result<Option<ExecutionWord>, RegionSetTermBuildRejection> {
        if self.is_encode_fenced() {
            return Err(RegionSetTermBuildRejection::EncodeFenced);
        }
        let built = self.region.try_append_cons(head, tail)?;
        if built.is_some() {
            self.policy.account_constructed_words(2);
            // The cell is young occupancy like any other build: crossing the
            // soft cap must end the slot for collection here, not at the next
            // reduction-budget boundary.
            dreamvm_term::commit_young_alloc_words(2);
        }
        Ok(built)
    }

    /// Append one tuple into vacant young capacity, if it fits.
    ///
    /// # Errors
    /// Rejects the interpreter-private non-value sentinel as an element.
    #[doc(hidden)]
    pub fn try_put_tuple(
        &mut self,
        fields: &[ExecutionWord],
    ) -> Result<Option<ExecutionWord>, RegionSetTermBuildRejection> {
        if self.is_encode_fenced() {
            return Err(RegionSetTermBuildRejection::EncodeFenced);
        }
        let built = self.region.try_append_tuple(fields)?;
        if built.is_some() {
            self.policy.account_constructed_words(fields.len() + 1);
            dreamvm_term::commit_young_alloc_words(fields.len() + 1);
        }
        Ok(built)
    }

    /// Append one finite float into vacant cold-descriptor capacity, if it fits.
    ///
    /// # Errors
    /// Rejects encode-fenced heaps or non-finite floats before mutation.
    #[doc(hidden)]
    pub fn try_put_float(
        &mut self,
        value: f64,
    ) -> Result<Option<ExecutionWord>, RegionSetTermBuildRejection> {
        if self.is_encode_fenced() {
            return Err(RegionSetTermBuildRejection::EncodeFenced);
        }
        let built = self.region.try_append_float(value)?;
        if built.is_some() {
            self.policy.account_constructed_words(2);
            dreamvm_term::commit_young_alloc_words(2);
        }
        Ok(built)
    }

    /// Append one single-pair FlatMap update into vacant young capacity, if it
    /// is decided by immediate keys and fits in the young tail.
    #[doc(hidden)]
    pub fn try_put_flat_map_update(
        &mut self,
        exact: bool,
        source: ExecutionWord,
        key: ExecutionWord,
        value: ExecutionWord,
    ) -> Option<dreamvm_term::RegionSetInlineFlatMapUpdate> {
        if self.is_encode_fenced() {
            return None;
        }
        let built = self
            .region
            .try_append_flat_map_update(exact, source, key, value);
        if let Some(dreamvm_term::RegionSetInlineFlatMapUpdate::Updated {
            allocated_words, ..
        }) = built
            && allocated_words > 0
        {
            self.policy.account_constructed_words(allocated_words);
            dreamvm_term::commit_young_alloc_words(allocated_words);
        }
        built
    }

    /// Append a reversed proper list (`<= max_cells`) onto `tail` in vacant
    /// young capacity.
    #[doc(hidden)]
    pub fn try_reverse_proper_list_onto_tail(
        &mut self,
        list: ExecutionWord,
        tail: ExecutionWord,
        max_cells: usize,
    ) -> Result<Option<ExecutionWord>, RegionSetTermBuildRejection> {
        if self.is_encode_fenced() {
            return Err(RegionSetTermBuildRejection::EncodeFenced);
        }
        let Some((word, allocated_words)) = self
            .region
            .try_append_reversed_proper_list(list, tail, max_cells)?
        else {
            return Ok(None);
        };
        if allocated_words > 0 {
            self.policy.account_constructed_words(allocated_words);
            dreamvm_term::commit_young_alloc_words(allocated_words);
        }
        Ok(Some(word))
    }

    /// Append the UTF-8 codepoint list of `atom` in vacant young capacity.
    #[doc(hidden)]
    pub fn try_atom_to_list(
        &mut self,
        atom: ExecutionWord,
    ) -> Result<Option<ExecutionWord>, RegionSetTermBuildRejection> {
        if self.is_encode_fenced() {
            return Err(RegionSetTermBuildRejection::EncodeFenced);
        }
        let Some((word, allocated_words)) = self.region.try_append_atom_codepoints(atom)? else {
            return Ok(None);
        };
        if allocated_words > 0 {
            self.policy.account_constructed_words(allocated_words);
            dreamvm_term::commit_young_alloc_words(allocated_words);
        }
        Ok(Some(word))
    }

    /// Append a replaced-element tuple (`arity <= 16`) in vacant young capacity.
    #[doc(hidden)]
    pub fn try_setelement(
        &mut self,
        index_one_based: i64,
        tuple: ExecutionWord,
        value: ExecutionWord,
    ) -> Result<Option<ExecutionWord>, RegionSetTermBuildRejection> {
        if self.is_encode_fenced() {
            return Err(RegionSetTermBuildRejection::EncodeFenced);
        }
        let Some((word, allocated_words)) =
            self.region
                .try_append_setelement(index_one_based, tuple, value)?
        else {
            return Ok(None);
        };
        self.policy.account_constructed_words(allocated_words);
        dreamvm_term::commit_young_alloc_words(allocated_words);
        Ok(Some(word))
    }

    /// Append a byte-aligned `binary:part` slice in vacant young capacity.
    #[doc(hidden)]
    pub fn try_binary_part(
        &mut self,
        subject: ExecutionWord,
        byte_start: usize,
        byte_len: usize,
    ) -> Result<Option<ExecutionWord>, RegionSetTermBuildRejection> {
        if self.is_encode_fenced() {
            return Err(RegionSetTermBuildRejection::EncodeFenced);
        }
        let Some((word, physical_words, policy_words)) = self
            .region
            .try_append_binary_part(subject, byte_start, byte_len)?
        else {
            return Ok(None);
        };
        if policy_words > 0 {
            self.policy.account_constructed_words(policy_words);
        }
        if physical_words > 0 {
            dreamvm_term::commit_young_alloc_words(physical_words);
        }
        Ok(Some(word))
    }

    /// Append an ETS candidate bucket into vacant young capacity via `build`.
    #[doc(hidden)]
    pub fn try_put_ets_bucket_with<E>(
        &mut self,
        build: impl FnOnce(
            &mut dreamvm_term::RegionSetSegment<'_>,
        ) -> Result<Option<(ExecutionWord, usize, usize)>, E>,
    ) -> Result<Option<ExecutionWord>, E> {
        if self.is_encode_fenced() {
            return Ok(None);
        }
        let Some((word, physical_words, policy_words)) = build(&mut self.region)? else {
            return Ok(None);
        };
        if policy_words > 0 {
            self.policy.account_constructed_words(policy_words);
        }
        if physical_words > 0 {
            dreamvm_term::commit_young_alloc_words(physical_words);
        }
        Ok(Some(word))
    }

    /// Check whether a rootless PID leaf fits in vacant cold capacity.
    #[doc(hidden)]
    #[must_use]
    pub fn has_vacant_rootless_pid_capacity(&self, lease: &SchedulerTermLease) -> bool {
        !self.is_encode_fenced() && self.region.owner().has_vacant_rootless_pid_capacity(lease)
    }

    /// Check whether `direct_words` of bounded cons cells fit in vacant young capacity.
    #[doc(hidden)]
    #[must_use]
    pub fn has_vacant_bounded_cons_capacity(
        &self,
        lease: &SchedulerTermLease,
        direct_words: usize,
    ) -> bool {
        !self.is_encode_fenced()
            && self
                .region
                .owner()
                .has_vacant_bounded_cons_capacity(lease, direct_words)
    }

    /// Try a bounded rooted-cons plan before enumerating complete roots.
    ///
    /// Sources stay in the caller's selected slab. Transient pins validate the
    /// exact publication; only vacant nonmoving capacity can commit here.
    /// `NeedsGrowth` is consumed immediately through the complete-root sibling.
    ///
    /// # Errors
    ///
    /// Every typed rejection precedes direct-word or owner publication.
    #[doc(hidden)]
    pub fn try_bounded_cons_build<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        plan: PreparedTermBuildPlan,
        pins: Vec<RegionSetPinnedTerm>,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
    ) -> Result<ProcessRegionConsBuildAttempt, ProcessRegionConsBuildFailure<ResolveError>> {
        use ProcessRegionConsBuildFailure::{Build, Preparation};
        use ProcessRegionTermBuildPreparationFailure as Failure;
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(|error| Preparation(Failure::TermDomain(error)))?;
        let pin_count = pins.len();
        let prepared = plan
            .prepare_same_vm_process_term_build_with_transient_pins(resolve_atom, 0, pin_count)
            .map_err(|error| Preparation(Failure::Plan(error)))?;
        let local_roots = self
            .region
            .owner()
            .combine_complete_roots_and_pins(&identity, 0, core::iter::empty(), pins)
            .map_err(|error| Preparation(Failure::Pins(error)))?;
        let base = self.policy.region_set_binary_vheap_base();
        match self
            .region
            .owner_mut()
            .try_install_prepared_cons_build(lease, &local_roots, &prepared, base)
            .map_err(Build)?
        {
            Some(commit) => {
                debug_assert!(commit.rewritten_existing_roots.is_none());
                self.policy
                    .account_constructed_words(commit.allocation_words);
                self.policy.settle_region_set_binary_usage(
                    commit.replacement_young_binary_words,
                    commit.replacement_old_binary_words,
                );
                Ok(ProcessRegionConsBuildAttempt::Appended(ProcessBuiltTerm {
                    fragment_words: 0,
                    fragment_span: None,
                    cohort_outputs: None,
                    literal_area_admissions: None,
                    word: commit.exported_root,
                    _thread_bound: core::marker::PhantomData,
                }))
            }
            None => Ok(ProcessRegionConsBuildAttempt::NeedsGrowth(
                PreparedProcessRegionConsBuild {
                    identity,
                    local_roots,
                    plan: prepared,
                },
            )),
        }
    }

    /// Consume a cons growth receipt under the complete selected root authority.
    ///
    /// The source stamp, all scratch, and ordinal arithmetic precede growth.
    /// Its single replacement rewrites complete roots and bounded transient
    /// inputs together. Only the complete prefix is published back to holders;
    /// postcollection semantic refresh finishes before the opaque result leaves.
    /// The returned extent is diagnostic; scheduler work is not billed
    /// for the build.
    ///
    /// # Errors
    ///
    /// Every rejection conserves the original owner and caller root slots.
    #[doc(hidden)]
    pub fn grow_bounded_cons_build<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        mut pending: PreparedProcessRegionConsBuild,
        capability: Option<&dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, ProcessRegionPostCollection<'roots>),
            InventoryError,
        >,
    ) -> Result<(ProcessBuiltTerm, usize, bool), ProcessRegionConsGrowthFailure<InventoryError>>
    {
        use ProcessRegionConsGrowthFailure::{Allocation, Build, Inventory};
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(|error| Build(RegionSetTermBuildRejection::TermDomain(error)))?;
        if !identity.same_publication(&pending.identity) {
            return Err(Build(RegionSetTermBuildRejection::InvalidBuiltTerm));
        }
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let (mut roots, refresh) = build(&mut admission).map_err(Inventory)?;
        drop(admission);
        let complete_count = roots.len();
        let combined_count = complete_count
            .checked_add(pending.local_roots.len())
            .ok_or(Allocation)?;
        let mut words = Vec::new();
        words
            .try_reserve_exact(combined_count)
            .map_err(|_| Allocation)?;
        words.extend(roots.iter().copied());
        words.extend(pending.local_roots.iter().copied());
        pending
            .plan
            .prepend_existing_root_prefix(complete_count)
            .map_err(Build)?;
        let base = self.policy.region_set_binary_vheap_base();
        let (commit, work) = self
            .region
            .owner_mut()
            .install_prepared_cons_build_growing(
                lease,
                words.into_boxed_slice(),
                &pending.plan,
                base,
            )
            .map_err(Build)?;
        let rewritten = commit
            .rewritten_existing_roots
            .as_ref()
            .expect("cons growth returns its complete rewritten root prefix");
        roots.publish_rewritten(self.region.owner(), lease, &rewritten[..complete_count]);
        refresh.run(
            self.region.owner(),
            lease,
            capability,
            &rewritten[..complete_count],
        );
        self.policy
            .account_constructed_words(commit.allocation_words);
        self.policy.settle_region_set_binary_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        Ok((
            ProcessBuiltTerm {
                fragment_words: 0,
                fragment_span: None,
                cohort_outputs: None,
                literal_area_admissions: None,
                word: commit.exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            work,
            commit.retirement_incident,
        ))
    }

    /// Try the existing nonmoving result writer before complete-root admission.
    ///
    /// # Errors
    /// Qualification and preparation reject before mutation; a prepared refusal
    /// retains its exact source-publication receipt and local input cohort.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the prepared source cohort"
    )]
    pub fn try_term_tail_build<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        plan: PreparedTermBuildPlan,
        pins: Vec<RegionSetPinnedTerm>,
        mut resolve_atom: impl AtomResolver<Error = ResolveError>,
    ) -> Result<ProcessRegionTermTailBuildAttempt, ProcessRegionTermTailBuildFailure<ResolveError>>
    {
        use ProcessRegionTermBuildPreparationFailure as Failure;
        let identity = match self.region.owner().root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(error) => {
                return Err(ProcessRegionTermTailBuildFailure::Unprepared {
                    plan,
                    failure: Failure::TermDomain(error),
                });
            }
        };
        if pins.is_empty() {
            match plan.prepare_rootless_scalar(|atom| resolve_atom.resolve(atom)) {
                Ok(Some(word)) => {
                    // Atom resolution can close the domain through its callback.
                    // Match the ordinary installer's post-resolution admission.
                    if let Err(error) = self.region.owner().validate_term_publication(lease) {
                        return Err(ProcessRegionTermTailBuildFailure::Unprepared {
                            plan,
                            failure: Failure::TermDomain(error),
                        });
                    }
                    return Ok(ProcessRegionTermTailBuildAttempt::Appended(
                        ProcessBuiltTerm {
                            fragment_words: 0,
                            fragment_span: None,
                            cohort_outputs: None,
                            literal_area_admissions: None,
                            word,
                            _thread_bound: core::marker::PhantomData,
                        },
                    ));
                }
                Ok(None) => {}
                Err(error) => {
                    return Err(ProcessRegionTermTailBuildFailure::Unprepared {
                        plan,
                        failure: Failure::Plan(error),
                    });
                }
            }
        }
        let pin_count = pins.len();
        let local_roots = match self
            .region
            .owner()
            .combine_complete_roots_and_pins_retained(&identity, 0, core::iter::empty(), pins)
        {
            Ok(roots) => roots,
            Err(error) => {
                return Err(ProcessRegionTermTailBuildFailure::Unprepared {
                    plan,
                    failure: Failure::Pins(error),
                });
            }
        };
        let plan = match plan.prepare_same_vm_process_term_build_with_transient_pins_recovering(
            resolve_atom,
            0,
            pin_count,
        ) {
            Ok(plan) => plan,
            Err((plan, error)) => {
                return Err(ProcessRegionTermTailBuildFailure::Unprepared {
                    plan,
                    failure: Failure::Plan(error),
                });
            }
        };
        let base = self.policy.region_set_binary_vheap_base();
        match self
            .region
            .owner_mut()
            .try_install_prepared_term_tail_build(lease, &local_roots, plan, base)
        {
            Ok(Ok(commit)) => {
                debug_assert!(commit.rewritten_existing_roots.is_none());
                self.policy
                    .account_constructed_words(commit.allocation_words);
                self.policy.settle_region_set_binary_usage(
                    commit.replacement_young_binary_words,
                    commit.replacement_old_binary_words,
                );
                Ok(ProcessRegionTermTailBuildAttempt::Appended(
                    ProcessBuiltTerm {
                        fragment_words: 0,
                        fragment_span: None,
                        cohort_outputs: commit.cohort_outputs,
                        literal_area_admissions: None,
                        word: commit.exported_root,
                        _thread_bound: core::marker::PhantomData,
                    },
                ))
            }
            Ok(Err(plan)) => Ok(ProcessRegionTermTailBuildAttempt::NeedsInventory(
                PreparedProcessRegionTermTailBuild {
                    identity,
                    local_roots,
                    plan,
                },
            )),
            Err((plan, rejection)) => Err(ProcessRegionTermTailBuildFailure::Refused {
                pending: PreparedProcessRegionTermTailBuild {
                    identity,
                    local_roots,
                    plan,
                },
                rejection,
            }),
        }
    }

    /// Rebind a tail miss under complete roots using the original prepared plan.
    ///
    /// # Errors
    /// Stale publication, inventory, scratch and ordinal refusal retain the
    /// original pending receipt without changing any resident holder.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the prepared source cohort"
    )]
    pub fn prepare_term_tail_build_with_inventory<'heap, 'roots, InventoryError>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        mut pending: PreparedProcessRegionTermTailBuild,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionTermBuilder<'heap, 'roots>,
        (
            PreparedProcessRegionTermTailBuild,
            ProcessRegionTermTailInventoryFailure<InventoryError>,
        ),
    > {
        use ProcessRegionTermBuildPreparationFailure as Failure;
        let preparation = (|| {
            let identity = self
                .region
                .owner()
                .root_scan_identity(lease)
                .map_err(Failure::TermDomain)?;
            if !identity.same_publication(&pending.identity) {
                return Err(ProcessRegionTermTailInventoryFailure::Build(
                    RegionSetTermBuildRejection::InvalidBuiltTerm,
                ));
            }
            let mut admission =
                ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
            let roots = build(&mut admission).map_err(Failure::Inventory)?;
            drop(admission);
            let count = roots
                .len()
                .checked_add(pending.local_roots.len())
                .ok_or(Failure::RootScratchAllocationFailure)?;
            let mut words = Vec::new();
            words
                .try_reserve_exact(count)
                .map_err(|_| Failure::RootScratchAllocationFailure)?;
            words.extend(roots.iter().copied());
            words.extend(pending.local_roots.iter().copied());
            pending
                .plan
                .prepend_existing_root_prefix(roots.len())
                .map_err(ProcessRegionTermTailInventoryFailure::Build)?;
            Ok((roots, words.into_boxed_slice()))
        })();
        match preparation {
            Ok((roots, root_words)) => Ok(ProcessRegionTermBuilder {
                heap: self.reborrow(),
                lease,
                roots,
                root_words,
                prepared: pending.plan,
                _thread_bound: core::marker::PhantomData,
            }),
            Err(failure) => Err((pending, failure)),
        }
    }

    /// Prepare one direct term build over transaction-local resident pins.
    ///
    /// The complete process root inventory remains the published prefix. Pins
    /// are requalified and appended only to private replacement scratch, then
    /// discarded after the result graph has linked their rewritten values.
    ///
    /// # Errors
    ///
    /// Returns a typed domain, inventory, pin, semantic-plan, or exact
    /// scratch-allocation rejection before heap mutation.
    pub fn prepare_term_build_with_pins<'heap, 'roots, InventoryError, ResolveError>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        plan: PreparedTermBuildPlan,
        pins: Vec<RegionSetPinnedTerm>,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionTermBuilder<'heap, 'roots>,
        ProcessRegionTermBuildPreparationFailure<InventoryError, ResolveError>,
    > {
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionTermBuildPreparationFailure::TermDomain)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity.clone());
        let roots =
            build(&mut admission).map_err(ProcessRegionTermBuildPreparationFailure::Inventory)?;
        drop(admission);

        let complete_root_count = roots.len();
        let pin_count = pins.len();
        let prepared = plan
            .prepare_same_vm_process_term_build_with_transient_pins(
                resolve_atom,
                complete_root_count,
                pin_count,
            )
            .map_err(ProcessRegionTermBuildPreparationFailure::Plan)?;
        let root_words = self
            .region
            .owner()
            .combine_complete_roots_and_pins(
                &identity,
                complete_root_count,
                roots.iter().copied(),
                pins,
            )
            .map_err(ProcessRegionTermBuildPreparationFailure::Pins)?;
        Ok(ProcessRegionTermBuilder {
            heap: self.reborrow(),
            lease,
            roots,
            root_words,
            prepared,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Prepare one rootless build while preserving its portable plan when the
    /// complete process inventory refuses admission.
    ///
    /// This is the retry boundary for callback-complete selected native
    /// terminals. The plan is returned only for the inventory refusal that is
    /// safe to retry. Exact-domain, plan-resolution, scratch, pin, and later
    /// build failures remain terminal and retire the plan normally.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "inventory refusal preserves the exact move-only plan without allocating"
    )]
    pub fn prepare_rootless_term_build_recovering_inventory<
        'heap,
        'roots,
        InventoryError,
        ResolveError,
    >(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        plan: PreparedTermBuildPlan,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionTermBuilder<'heap, 'roots>,
        ProcessRegionRootlessTermBuildPreparationFailure<InventoryError, ResolveError>,
    > {
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionRootlessTermBuildPreparationFailure::TermDomain)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity.clone());
        let roots = match build(&mut admission) {
            Ok(roots) => roots,
            Err(rejection) => {
                return Err(
                    ProcessRegionRootlessTermBuildPreparationFailure::Inventory { rejection, plan },
                );
            }
        };
        drop(admission);

        let complete_root_count = roots.len();
        let prepared = plan
            .prepare_same_vm_process_term_build_with_transient_pins(
                resolve_atom,
                complete_root_count,
                0,
            )
            .map_err(ProcessRegionRootlessTermBuildPreparationFailure::Plan)?;
        let root_words = self
            .region
            .owner()
            .combine_complete_roots_and_pins(
                &identity,
                complete_root_count,
                roots.iter().copied(),
                Vec::new(),
            )
            .map_err(ProcessRegionRootlessTermBuildPreparationFailure::Roots)?;
        Ok(ProcessRegionTermBuilder {
            heap: self.reborrow(),
            lease,
            roots,
            root_words,
            prepared,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Prepare one fused activated-literal import and enclosing term build.
    ///
    /// Zero, one, or two ordered literal roles become the builder's exact
    /// local root cohort. Literal qualification, atom resolution, complete
    /// root inventory construction, validation, and scratch allocation all
    /// finish before the returned installer may enter RegionSet mutation.
    /// No imported role is exposed as a resident holder.
    ///
    /// # Errors
    ///
    /// Returns a typed domain, literal/build preparation, inventory, or exact
    /// root-scratch rejection before destination mutation.
    pub fn prepare_same_vm_module_literal_term_build<
        'heap,
        'roots,
        InventoryError,
        ResolveError,
    >(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        imported: PreparedModuleLiteralValueBatch,
        plan: PreparedTermBuildPlan,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionModuleLiteralTermBuildInstaller<'heap, 'roots>,
        ProcessRegionModuleLiteralTermBuildPreparationFailure<InventoryError, ResolveError>,
    > {
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionModuleLiteralTermBuildPreparationFailure::TermDomain)?;
        let prepared = plan
            .prepare_same_vm_module_literal_term_build(imported, resolve_atom)
            .map_err(ProcessRegionModuleLiteralTermBuildPreparationFailure::Build)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let roots = build(&mut admission)
            .map_err(ProcessRegionModuleLiteralTermBuildPreparationFailure::Inventory)?;
        drop(admission);

        let root_words = exact_root_scratch(roots.len(), roots.iter()).ok_or(
            ProcessRegionModuleLiteralTermBuildPreparationFailure::RootScratchAllocationFailure,
        )?;
        Ok(ProcessRegionModuleLiteralTermBuildInstaller {
            heap: self.reborrow(),
            lease,
            roots,
            root_words: root_words.into_boxed_slice(),
            prepared,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Try a qualified shallow record append before complete-root enumeration.
    ///
    /// # Errors
    /// Returns the exact preparation or append refusal before owner mutation.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains its exact cohort without another allocation"
    )]
    pub fn try_native_record_term_build<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        imported: PreparedModuleLiteralValueBatch,
        plan: PreparedTermBuildPlan,
        pins: Vec<RegionSetPinnedTerm>,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        charge: impl FnMut(usize),
    ) -> Result<ProcessRegionRecordBuildAttempt, ProcessRegionRecordBuildFailure<ResolveError>>
    {
        let qualification = (|| {
            let identity = self
                .region
                .owner()
                .root_scan_identity(lease)
                .map_err(ProcessRegionRecordBuildFailure::TermDomain)?;
            let count = pins.len();
            let local_roots = self
                .region
                .owner()
                .combine_complete_roots_and_pins(&identity, 0, core::iter::empty(), pins)
                .map_err(ProcessRegionRecordBuildFailure::Pins)?;
            let mut ordinals = Vec::new();
            ordinals.try_reserve_exact(count).map_err(|_| {
                ProcessRegionRecordBuildFailure::Pins(RegionSetPinnedTermBatchRejection::Allocation)
            })?;
            if ordinals.capacity() != count {
                return Err(ProcessRegionRecordBuildFailure::Pins(
                    RegionSetPinnedTermBatchRejection::Allocation,
                ));
            }
            ordinals.extend(0..count);
            let map = TermBuildRootMap::from_complete_inventory_ordinals(
                count,
                ordinals.into_boxed_slice(),
            )
            .expect("identity local record ordinals are unique and in range");
            Ok((identity, local_roots, map))
        })();
        let (identity, local_roots, map) = match qualification {
            Ok(qualified) => qualified,
            Err(failure) => {
                return Err(if imported.retire_contained() {
                    ProcessRegionRecordBuildFailure::Retirement
                } else {
                    failure
                });
            }
        };
        let prepared = plan
            .prepare_same_vm_native_record_term_build(imported, resolve_atom, map)
            .map_err(ProcessRegionRecordBuildFailure::Build)?;
        let base = self.policy.region_set_binary_vheap_base();
        match self.region.owner_mut().try_install_prepared_record_build(
            lease,
            &local_roots,
            prepared,
            base,
            charge,
        ) {
            Ok(Ok(commit)) => {
                self.policy
                    .account_constructed_words(commit.allocation_words);
                self.policy.settle_region_set_binary_usage(
                    commit.replacement_young_binary_words,
                    commit.replacement_old_binary_words,
                );
                Ok(ProcessRegionRecordBuildAttempt::Appended(
                    ProcessBuiltTerm {
                        fragment_words: 0,
                        fragment_span: None,
                        cohort_outputs: None,
                        literal_area_admissions: None,
                        word: commit.exported_root,
                        _thread_bound: core::marker::PhantomData,
                    },
                ))
            }
            Ok(Err(prepared)) => Ok(ProcessRegionRecordBuildAttempt::NeedsInventory(
                PreparedProcessRegionRecordBuild {
                    identity,
                    local_roots,
                    prepared,
                },
            )),
            Err((prepared, rejection)) => Err(ProcessRegionRecordBuildFailure::Install {
                pending: PreparedProcessRegionRecordBuild {
                    identity,
                    local_roots,
                    prepared,
                },
                rejection,
            }),
        }
    }

    /// Rebind the same record cohort after admitting complete moving roots.
    ///
    /// # Errors
    /// A stale publication, root word, or mapping returns the retained cohort unchanged.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the exact prepared cohort"
    )]
    pub fn prepare_native_record_build_with_inventory<'heap, 'roots, InventoryError>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        mut pending: PreparedProcessRegionRecordBuild,
        root_map: TermBuildRootMap,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionModuleLiteralTermBuildInstaller<'heap, 'roots>,
        (
            PreparedProcessRegionRecordBuild,
            ProcessRegionTermTailInventoryFailure<InventoryError>,
        ),
    > {
        let preparation = (|| {
            let identity = self
                .region
                .owner()
                .root_scan_identity(lease)
                .map_err(ProcessRegionTermBuildPreparationFailure::TermDomain)?;
            if !identity.same_publication(&pending.identity) {
                return Err(ProcessRegionTermTailInventoryFailure::Build(
                    RegionSetTermBuildRejection::InvalidBuiltTerm,
                ));
            }
            let mut admission =
                ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
            let roots = build(&mut admission)
                .map_err(ProcessRegionTermBuildPreparationFailure::Inventory)?;
            drop(admission);
            let mut words = Vec::new();
            words.try_reserve_exact(roots.len()).map_err(|_| {
                ProcessRegionTermBuildPreparationFailure::RootScratchAllocationFailure
            })?;
            if words.capacity() != roots.len() {
                return Err(
                    ProcessRegionTermBuildPreparationFailure::RootScratchAllocationFailure.into(),
                );
            }
            words.extend(roots.iter().copied());
            pending
                .prepared
                .rebind_record_roots(&pending.local_roots, &words, root_map)
                .map_err(ProcessRegionTermTailInventoryFailure::Build)?;
            Ok((roots, words.into_boxed_slice()))
        })();
        match preparation {
            Ok((roots, root_words)) => Ok(ProcessRegionModuleLiteralTermBuildInstaller {
                heap: self.reborrow(),
                lease,
                roots,
                root_words,
                prepared: pending.prepared,
                _thread_bound: core::marker::PhantomData,
            }),
            Err(failure) => Err((pending, failure)),
        }
    }

    /// Prepare one fused resident-root and activated-default record build.
    #[doc(hidden)]
    pub fn prepare_same_vm_native_record_term_build<'heap, 'roots, InventoryError, ResolveError>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        imported: PreparedModuleLiteralValueBatch,
        plan: PreparedTermBuildPlan,
        root_map: TermBuildRootMap,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionModuleLiteralTermBuildInstaller<'heap, 'roots>,
        ProcessRegionModuleLiteralTermBuildPreparationFailure<InventoryError, ResolveError>,
    > {
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionModuleLiteralTermBuildPreparationFailure::TermDomain)?;
        let prepared = plan
            .prepare_same_vm_native_record_term_build(imported, resolve_atom, root_map)
            .map_err(ProcessRegionModuleLiteralTermBuildPreparationFailure::Build)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let roots = build(&mut admission)
            .map_err(ProcessRegionModuleLiteralTermBuildPreparationFailure::Inventory)?;
        drop(admission);

        let root_words = exact_root_scratch(roots.len(), roots.iter()).ok_or(
            ProcessRegionModuleLiteralTermBuildPreparationFailure::RootScratchAllocationFailure,
        )?;
        Ok(ProcessRegionModuleLiteralTermBuildInstaller {
            heap: self.reborrow(),
            lease,
            roots,
            root_words: root_words.into_boxed_slice(),
            prepared,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Prepare one fused OwnedTerm import and enclosing semantic build.
    ///
    /// Ordered owned values become the builder's exact local root cohort.
    /// Portable and compound role qualification, atom admission, complete
    /// root inventory construction, validation, and scratch allocation all
    /// finish before the returned installer may mutate the RegionSet. No
    /// imported role becomes a process holder.
    ///
    /// # Errors
    ///
    /// Returns a typed domain, owned/build preparation, inventory, or exact
    /// root-scratch rejection before destination mutation.
    pub fn prepare_same_vm_owned_term_term_build<
        'heap,
        'roots,
        InventoryError,
        Resolve,
        ResolveError,
    >(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        owned: Vec<OwnedTerm>,
        plan: PreparedTermBuildPlan,
        resolve_atom: Resolve,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionOwnedTermTermBuildInstaller<'heap, 'roots>,
        ProcessRegionOwnedTermTermBuildPreparationFailure<InventoryError, ResolveError>,
    >
    where
        Resolve: AtomResolver<Error = ResolveError>,
    {
        self.prepare_borrowed_owned_term_term_build(lease, &owned, plan, resolve_atom, build)
    }

    /// Prepare an owned-input deferred message under its original immutable
    /// builder loan. The caller retains that builder until resident restoration.
    /// # Errors
    /// Returns the ordinary owner, source, inventory or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_borrowed_owned_term_term_build<
        'heap,
        'roots,
        InventoryError,
        Resolve,
        ResolveError,
    >(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        owned: &[OwnedTerm],
        plan: PreparedTermBuildPlan,
        resolve_atom: Resolve,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionOwnedTermTermBuildInstaller<'heap, 'roots>,
        ProcessRegionOwnedTermTermBuildPreparationFailure<InventoryError, ResolveError>,
    >
    where
        Resolve: AtomResolver<Error = ResolveError>,
    {
        self.prepare_borrowed_owned_term_term_build_with_root_map(
            lease,
            owned,
            plan,
            resolve_atom,
            None,
            build,
        )
    }

    /// Prepare resident roots followed by borrowed owned roles in the same
    /// original import transaction. The caller retains the owned input cohort
    /// through destination restoration, including refusal and unwind.
    ///
    /// # Errors
    /// Returns the ordinary domain, source, plan, or inventory refusal before
    /// any destination publication.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "the mixed transaction retains both source cohorts and its actual inventory"
    )]
    pub fn prepare_borrowed_owned_term_term_build_with_roots<
        'heap,
        'roots,
        InventoryError,
        Resolve,
        ResolveError,
    >(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        owned: &[OwnedTerm],
        plan: PreparedTermBuildPlan,
        resolve_atom: Resolve,
        root_map: TermBuildRootMap,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionOwnedTermTermBuildInstaller<'heap, 'roots>,
        ProcessRegionOwnedTermTermBuildPreparationFailure<InventoryError, ResolveError>,
    >
    where
        Resolve: AtomResolver<Error = ResolveError>,
    {
        self.prepare_borrowed_owned_term_term_build_with_root_map(
            lease,
            owned,
            plan,
            resolve_atom,
            Some(root_map),
            build,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one implementation prepares the actual imported-only or mixed root binding"
    )]
    fn prepare_borrowed_owned_term_term_build_with_root_map<
        'heap,
        'roots,
        InventoryError,
        Resolve,
        ResolveError,
    >(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        owned: &[OwnedTerm],
        plan: PreparedTermBuildPlan,
        resolve_atom: Resolve,
        root_map: Option<TermBuildRootMap>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionOwnedTermTermBuildInstaller<'heap, 'roots>,
        ProcessRegionOwnedTermTermBuildPreparationFailure<InventoryError, ResolveError>,
    >
    where
        Resolve: AtomResolver<Error = ResolveError>,
    {
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionOwnedTermTermBuildPreparationFailure::TermDomain)?;
        let prepared = match root_map {
            Some(root_map) => plan.prepare_same_vm_owned_term_term_build_borrowed_with_roots(
                owned,
                resolve_atom,
                root_map,
            ),
            None => plan.prepare_borrowed_owned_term_term_build(owned, resolve_atom),
        }
        .map_err(ProcessRegionOwnedTermTermBuildPreparationFailure::Build)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let roots = build(&mut admission)
            .map_err(ProcessRegionOwnedTermTermBuildPreparationFailure::Inventory)?;
        drop(admission);

        let root_words = exact_root_scratch(roots.len(), roots.iter()).ok_or(
            ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure,
        )?;
        Ok(ProcessRegionOwnedTermTermBuildInstaller {
            heap: self.reborrow(),
            lease,
            roots,
            root_words: root_words.into_boxed_slice(),
            prepared,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Prepare one guarded staged-message build over owned source roles.
    ///
    /// Holder admission and exact root scratch complete while both the owned
    /// roles and semantic plan remain in caller-owned options. A temporary
    /// holder or scratch rejection can therefore restore the exact stable
    /// producer front. Source qualification consumes both inputs only after
    /// those retryable gates, so a later build rejection is a permanent
    /// source failure.
    #[doc(hidden)]
    pub fn prepare_guarded_owned_term_term_build<
        'heap,
        'roots,
        InventoryError,
        Resolve,
        ResolveError,
    >(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        owned: &mut Option<Vec<OwnedTerm>>,
        plan: &mut Option<PreparedTermBuildPlan>,
        resolve_atom: Resolve,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionRecoverableOwnedTermTermBuildInstaller<'heap, 'roots>,
        ProcessRegionOwnedTermTermBuildPreparationFailure<InventoryError, ResolveError>,
    >
    where
        Resolve: AtomResolver<Error = ResolveError>,
    {
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionOwnedTermTermBuildPreparationFailure::TermDomain)?;
        if self.is_encode_fenced() {
            return Err(ProcessRegionOwnedTermTermBuildPreparationFailure::EncodeFenced);
        }
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let roots = build(&mut admission)
            .map_err(ProcessRegionOwnedTermTermBuildPreparationFailure::Inventory)?;
        drop(admission);

        #[cfg(test)]
        if FAIL_NEXT_GUARDED_ROOT_SCRATCH.with(|fail| fail.replace(false)) {
            return Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure,
            );
        }
        let root_words = exact_root_scratch(roots.len(), roots.iter()).ok_or(
            ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure,
        )?;

        let source_plan = plan
            .take()
            .expect("a guarded message source retains its semantic plan until admission");
        let source_owned = owned
            .take()
            .expect("a guarded message source remains owned until admission");
        let recoverable = match source_plan
            .prepare_same_vm_owned_term_term_build_recoverable(source_owned, resolve_atom)
        {
            Ok(prepared) => prepared,
            Err(failure) => {
                *owned = Some(failure.owned);
                *plan = Some(failure.plan);
                return Err(ProcessRegionOwnedTermTermBuildPreparationFailure::Build(
                    failure.rejection,
                ));
            }
        };
        let (prepared, retry_owned, retry_plan) = recoverable.into_parts();
        Ok(ProcessRegionRecoverableOwnedTermTermBuildInstaller {
            heap: self.reborrow(),
            lease,
            roots,
            root_words: root_words.into_boxed_slice(),
            prepared,
            retry_owned,
            retry_plan,
            _thread_bound: core::marker::PhantomData,
        })
    }
}

/// Preparation failure before a staged Fragment message is consumed.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionFragmentInstallPreparationFailure<InventoryError> {
    /// The destination retains an encode read claim; original sources remain owned.
    EncodeFenced,
    /// The scheduler lease does not name the process owner domain.
    TermDomain(TermDomainClockRejection),
    /// The exact holder inventory rejected before source consumption.
    Inventory(InventoryError),
    /// Root-value scratch allocation failed before source consumption.
    RootScratchAllocationFailure,
}

/// Preparation failure before one direct destination build.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionTermBuildPreparationFailure<InventoryError, ResolveError> {
    /// The scheduler lease does not name the process owner domain.
    TermDomain(TermDomainClockRejection),
    /// Semantic-plan atom or local-root preparation rejected before mutation.
    Plan(TermBuildPlanPreparationRejection<ResolveError>),
    /// The transaction-local pin cohort rejected exact owner requalification.
    Pins(RegionSetPinnedTermBatchRejection),
    /// The exact holder inventory rejected before builder construction.
    Inventory(InventoryError),
    /// Root-value scratch allocation failed before builder construction.
    RootScratchAllocationFailure,
}

/// Refusal before a same-owner message copy publishes its grown candidate.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessSameOwnerMessageConversionFailure<InventoryError> {
    Inventory(InventoryError),
    Roots(dreamvm_term::RegionSetPinnedTermBatchRejection),
    Build(RegionSetTermBuildRejection),
}

/// Preparation failure for a callback-complete rootless term build.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "inventory refusal returns the unconsumed plan without allocating"
)]
pub enum ProcessRegionRootlessTermBuildPreparationFailure<InventoryError, ResolveError> {
    /// The term lease no longer names the exact destination owner.
    TermDomain(TermDomainClockRejection),
    /// The complete process inventory refused before consuming the plan.
    Inventory {
        /// Exact inventory rejection.
        rejection: InventoryError,
        /// Unchanged portable plan retained for the next attempt.
        plan: PreparedTermBuildPlan,
    },
    /// Atom resolution or portable-plan validation failed terminally.
    Plan(TermBuildPlanPreparationRejection<ResolveError>),
    /// Complete-root scratch construction failed terminally.
    Roots(RegionSetPinnedTermBatchRejection),
}

/// Preparation failure before a fused module-literal build may mutate B5.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionModuleLiteralTermBuildPreparationFailure<InventoryError, ResolveError> {
    /// The scheduler lease does not name the process owner domain.
    TermDomain(TermDomainClockRejection),
    /// Literal qualification or enclosing plan preparation rejected.
    Build(ModuleLiteralTermBuildPreparationRejection<ResolveError>),
    /// The exact holder inventory rejected before source transit.
    Inventory(InventoryError),
    /// Exact root-value scratch could not be reserved before source transit.
    RootScratchAllocationFailure,
}

/// Preparation failure before a fused OwnedTerm build may mutate B5.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionOwnedTermTermBuildPreparationFailure<InventoryError, ResolveError> {
    /// The destination retains an encode read claim; original sources remain owned.
    EncodeFenced,
    /// The scheduler lease does not name the process owner domain.
    TermDomain(TermDomainClockRejection),
    /// Owned-role qualification or enclosing plan preparation rejected.
    Build(OwnedTermTermBuildPreparationRejection<ResolveError>),
    /// The exact holder inventory rejected before source transit.
    Inventory(InventoryError),
    /// Exact root-value scratch could not be reserved before source transit.
    RootScratchAllocationFailure,
}

/// A nonmoving point commit or its exact transient moving handoff.
#[doc(hidden)]
#[must_use = "a local point must publish or admit its complete moving roots"]
pub enum ProcessRegionMapUpdatePointAttempt {
    Committed(ProcessRegionMapUpdatePointCommit),
    NeedsInventory(PreparedProcessRegionMapUpdatePoint),
}

/// Postcommit status for one holder-private map-update result point.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessRegionMapUpdatePointCommit {
    pub changed: bool,
    pub retirement_incident: bool,
}

/// Prepared one-shot direct construction under a complete process inventory.
#[doc(hidden)]
pub struct ProcessRegionTermBuilder<'heap, 'roots> {
    heap: ProcessTermScope<'heap>,
    lease: &'heap SchedulerTermLease,
    roots: Rootset<'roots>,
    root_words: Box<[ExecutionWord]>,
    prepared: PreparedTermBuild,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

enum PreparedBuildRefEvents<'reserve, 'events> {
    Message {
        reserve_fragment_slot: &'reserve mut dyn FnMut() -> Result<(), RegionSetTermBuildRejection>,
        ref_events: Option<&'events mut dyn FnMut([u32; 3])>,
        first_tuple_child: bool,
    },
    TuplePayload(&'events mut dyn FnMut([u32; 3])),
}

/// Refusal before a rootless PID result publishes.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionRootlessPidBuildFailure<InventoryError, ResolveError> {
    /// Existing owner, plan, scratch, or complete-inventory preparation failed.
    Preparation(ProcessRegionTermBuildPreparationFailure<InventoryError, ResolveError>),
    /// Exact source qualification or nonmoving construction failed.
    Build(RegionSetTermBuildRejection),
}

impl<InventoryError, ResolveError>
    From<ProcessRegionTermBuildPreparationFailure<InventoryError, ResolveError>>
    for ProcessRegionRootlessPidBuildFailure<InventoryError, ResolveError>
{
    fn from(
        failure: ProcessRegionTermBuildPreparationFailure<InventoryError, ResolveError>,
    ) -> Self {
        Self::Preparation(failure)
    }
}

/// A rootless PID result or its unchanged capacity-miss receipt.
#[doc(hidden)]
#[must_use = "a PID result must publish or its inventory receipt must settle"]
#[allow(
    clippy::large_enum_variant,
    reason = "retaining the original prepared plan needs no allocation on a capacity miss"
)]
pub enum ProcessRegionRootlessPidBuildAttempt {
    /// Existing vacant record capacity committed without moving roots.
    Appended(ProcessBuiltTerm),
    /// The same prepared result needs a complete moving-root inventory.
    NeedsInventory(PreparedProcessRegionRootlessPidBuild),
}

/// Exact-publication receipt for a rootless PID capacity miss.
#[doc(hidden)]
#[must_use = "a retained PID plan must install under complete roots or retire"]
pub struct PreparedProcessRegionRootlessPidBuild {
    identity: RegionRootScanIdentity,
    plan: PreparedTermBuild,
}

/// A nonmoving result or the exact prepared full-inventory fallback.
#[doc(hidden)]
#[must_use = "a tail result must publish or its pending receipt must settle"]
#[allow(
    clippy::large_enum_variant,
    reason = "the capacity miss retains its exact prepared cohort without another allocation"
)]
pub enum ProcessRegionTermTailBuildAttempt {
    /// Vacant capacity committed without moving existing roots.
    Appended(ProcessBuiltTerm),
    /// The original plan requires the complete moving-root inventory.
    NeedsInventory(PreparedProcessRegionTermTailBuild),
}

/// A qualified record append result or its unchanged moving fallback.
#[doc(hidden)]
#[must_use = "a record attempt must publish or retire"]
#[allow(
    clippy::large_enum_variant,
    reason = "the miss retains its exact cohort without another allocation"
)]
pub enum ProcessRegionRecordBuildAttempt {
    /// The same owner appended the result without moving roots.
    Appended(ProcessBuiltTerm),
    /// The unchanged prepared cohort requires complete moving roots.
    NeedsInventory(PreparedProcessRegionRecordBuild),
}

/// Exact publication and local input receipt for a record append miss.
#[doc(hidden)]
#[must_use = "the retained record cohort must install or retire"]
pub struct PreparedProcessRegionRecordBuild {
    identity: RegionRootScanIdentity,
    local_roots: Box<[ExecutionWord]>,
    prepared: PreparedModuleLiteralTermBuild,
}

impl PreparedProcessRegionRecordBuild {
    /// Retire the unpublished cohort through its existing contained source owners.
    #[doc(hidden)]
    pub fn retire_contained(self) -> bool {
        self.prepared.retire_contained()
    }
}

/// A record attempt refused before mutation.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "refusal retains its exact cohort without another allocation"
)]
pub enum ProcessRegionRecordBuildFailure<ResolveError> {
    /// A retained literal source panicked while retiring under containment.
    Retirement,
    /// The exact owner lease rejected.
    TermDomain(TermDomainClockRejection),
    /// Local input pin qualification or scratch allocation rejected.
    Pins(RegionSetPinnedTermBatchRejection),
    /// The enclosing literal recipe rejected before mutation.
    Build(ModuleLiteralTermBuildPreparationRejection<ResolveError>),
    /// The append refused with every prepared source retained.
    Install {
        /// Original unpublished source cohort.
        pending: PreparedProcessRegionRecordBuild,
        /// Exact lower prepublication refusal.
        rejection: dreamvm_term::RegionSetFragmentInstallRejection,
    },
}

/// Same-publication transient-input preparation for one term-tail miss.
#[doc(hidden)]
#[must_use = "the prepared source cohort must install or retire"]
pub struct PreparedProcessRegionTermTailBuild {
    identity: RegionRootScanIdentity,
    local_roots: RegionSetPinnedRootScratch,
    plan: PreparedTermBuild,
}

/// Inert custody of the original pending tail and its exact local inputs.
/// It cannot publish or project words and retains no heap authority.
#[doc(hidden)]
#[must_use = "a pending tail must restore or retire"]
pub struct PreparedProcessRegionTermTailBuildTransfer {
    identity: RegionRootScanIdentity,
    local_roots: RegionSetPinnedRootScratch,
    plan: dreamvm_term::PreparedTermBuildTransfer,
}

impl PreparedProcessRegionTermTailBuild {
    /// Qualify every original transient root before whole-owner withdrawal.
    ///
    /// # Errors
    /// Rejects a foreign or stale publication without consuming the receipt.
    #[doc(hidden)]
    pub fn validate_owner_transfer(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        scope.validate_pending_term_tail_custody(lease, &self.identity, &self.local_roots)
    }

    /// Consume the exact receipt after complete-holder preflight.
    #[doc(hidden)]
    pub fn into_owner_transfer(self) -> PreparedProcessRegionTermTailBuildTransfer {
        let Self {
            identity,
            local_roots,
            plan,
        } = self;
        PreparedProcessRegionTermTailBuildTransfer {
            identity,
            local_roots,
            plan: plan.into_owner_transfer(),
        }
    }
}

impl PreparedProcessRegionTermTailBuildTransfer {
    /// Requalify the original publication before restoring any holder.
    ///
    /// # Errors
    /// Rejects a foreign or stale publication with all flight custody intact.
    #[doc(hidden)]
    pub fn validate_owner_restore(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        scope.validate_pending_term_tail_custody(lease, &self.identity, &self.local_roots)
    }

    /// Restore after all holders qualify, without intervening execution or collection.
    #[doc(hidden)]
    pub fn restore(self) -> PreparedProcessRegionTermTailBuild {
        let Self {
            identity,
            local_roots,
            plan,
        } = self;
        PreparedProcessRegionTermTailBuild {
            identity,
            local_roots,
            plan: plan.restore(),
        }
    }
}

impl ProcessTermScope<'_> {
    fn validate_pending_term_tail_custody(
        &mut self,
        lease: &SchedulerTermLease,
        original: &RegionRootScanIdentity,
        roots: &RegionSetPinnedRootScratch,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        use dreamvm_term::RegionSetSemanticWorkspaceTransferRejection as Refusal;
        let observed = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(Refusal::TermDomain)?;
        for word in roots.iter().copied().chain(core::iter::once(self.nil())) {
            self.region
                .owner()
                .shallow_validate_root_word(original, word)
                .map_err(Refusal::Root)?;
        }
        // The canonical root validator checks the original stamp against this
        // owner. Compare the fresh lease-qualified publication as well.
        if !original.same_publication(&observed) {
            return Err(Refusal::Root(
                dreamvm_term::RegionRootValidationRejection::ScopeEpochMismatch {
                    owner: observed.scope_epoch(),
                    admitted: original.scope_epoch(),
                },
            ));
        }
        Ok(())
    }
}

/// A term-tail attempt refused before resident mutation.
#[doc(hidden)]
pub enum ProcessRegionTermTailBuildFailure<ResolveError> {
    /// Qualification or preparation retains every original move-only payload.
    Unprepared {
        /// Original portable semantic plan.
        plan: PreparedTermBuildPlan,
        /// First source or semantic preparation rejection.
        failure: ProcessRegionTermBuildPreparationFailure<core::convert::Infallible, ResolveError>,
    },
    /// The original prepared receipt remains available for retirement.
    Refused {
        /// Exact prepared source cohort.
        pending: PreparedProcessRegionTermTailBuild,
        /// First lower construction rejection.
        rejection: RegionSetTermBuildRejection,
    },
}

/// Complete-root admission refused before consuming a term-tail receipt.
#[doc(hidden)]
pub enum ProcessRegionTermTailInventoryFailure<InventoryError> {
    /// Domain, inventory or scratch preparation failed.
    Preparation(
        ProcessRegionTermBuildPreparationFailure<InventoryError, core::convert::Infallible>,
    ),
    /// Source publication or ordinal rebinding failed.
    Build(RegionSetTermBuildRejection),
}

impl<InventoryError>
    From<ProcessRegionTermBuildPreparationFailure<InventoryError, core::convert::Infallible>>
    for ProcessRegionTermTailInventoryFailure<InventoryError>
{
    fn from(
        failure: ProcessRegionTermBuildPreparationFailure<
            InventoryError,
            core::convert::Infallible,
        >,
    ) -> Self {
        Self::Preparation(failure)
    }
}

/// Result of a bounded cons build before any moving-root admission.
#[doc(hidden)]
#[must_use = "a cons result must publish or its growth receipt must be consumed"]
#[allow(
    clippy::large_enum_variant,
    reason = "the capacity miss retains its exact prepared cohort without another allocation"
)]
pub enum ProcessRegionConsBuildAttempt {
    /// Vacant direct capacity committed without moving existing roots.
    Appended(ProcessBuiltTerm),
    /// The same semantic plan needs complete roots for geometric growth.
    NeedsGrowth(PreparedProcessRegionConsBuild),
}

/// Move-only owner-stamped cons preparation consumed in the same stopped turn.
///
/// Its bounded transient inputs expose no word or owner projection. The caller
/// keeps the original sources in its resident root slab until publication.
#[doc(hidden)]
#[must_use = "prepared cons growth must settle under complete resident roots"]
pub struct PreparedProcessRegionConsBuild {
    identity: RegionRootScanIdentity,
    local_roots: Box<[ExecutionWord]>,
    plan: PreparedTermBuild,
}

/// A bounded cons attempt rejected before its first owner mutation.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionConsBuildFailure<ResolveError> {
    /// Owner, semantic-plan, or transient-pin preparation failed.
    Preparation(ProcessRegionTermBuildPreparationFailure<core::convert::Infallible, ResolveError>),
    /// Direct capacity or construction validation failed.
    Build(RegionSetTermBuildRejection),
}

/// A complete-root cons growth rejected without publishing a result.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionConsGrowthFailure<InventoryError> {
    /// The selected complete holder inventory refused admission.
    Inventory(InventoryError),
    /// Complete-root scratch could not be reserved.
    Allocation,
    /// The exact owner, source stamp, or geometric growth rejected.
    Build(RegionSetTermBuildRejection),
}

/// Prepared fused literal import and enclosing build under one root inventory.
#[doc(hidden)]
pub struct ProcessRegionModuleLiteralTermBuildInstaller<'heap, 'roots> {
    heap: ProcessTermScope<'heap>,
    lease: &'heap SchedulerTermLease,
    roots: Rootset<'roots>,
    root_words: Box<[ExecutionWord]>,
    prepared: PreparedModuleLiteralTermBuild,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Prepared fused OwnedTerm import and build under one root inventory.
#[doc(hidden)]
pub struct ProcessRegionOwnedTermTermBuildInstaller<'heap, 'roots> {
    heap: ProcessTermScope<'heap>,
    lease: &'heap SchedulerTermLease,
    roots: Rootset<'roots>,
    root_words: Box<[ExecutionWord]>,
    prepared: PreparedOwnedTermTermBuild,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Recoverable prepared owned-role build under one complete root inventory.
#[doc(hidden)]
pub struct ProcessRegionRecoverableOwnedTermTermBuildInstaller<'heap, 'roots> {
    heap: ProcessTermScope<'heap>,
    lease: &'heap SchedulerTermLease,
    roots: Rootset<'roots>,
    root_words: Box<[ExecutionWord]>,
    prepared: PreparedOwnedTermTermBuild,
    retry_owned: Vec<OwnedTerm>,
    retry_plan: PreparedTermBuildPlan,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Opaque destination-owned result of one committed direct term build.
///
/// The value grants no execution-word projection. Its sole production
/// consumer is the interpreter's holder-aware trap-result publisher, which
/// validates either a saved direct process-BIF X0 continuation or the generic
/// native/fiber X0 destination.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a built process term must publish into its reserved holder"]
pub struct ProcessBuiltTerm {
    pub(super) word: ExecutionWord,
    /// Words of a copied message that arrived as an attached fragment.
    pub(super) fragment_words: usize,
    /// Source-qualified allocations retained by this attached fragment.
    pub(super) fragment_span: Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
    pub(super) cohort_outputs: Option<Box<[ExecutionWord]>>,
    pub(super) literal_area_admissions:
        Option<triomphe::Arc<std::cell::OnceCell<Vec<dreamvm_term::ResidentLiteralAreaAdmission>>>>,
    pub(super) _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Admission custody that must outlive an unpublished process-heap value.
///
/// Direct cohort installs move their tokens without allocation. Fused built
/// outputs share a cell allocated before the RegionSet commit so split values
/// can each retain the same move-only admissions without allocating afterward.
#[derive(Debug, Default)]
#[doc(hidden)]
#[must_use = "literal-area admission must remain with the value until publication"]
pub enum ProcessLiteralAreaAdmissionCustody {
    /// No borrowed literal area was admitted.
    #[default]
    Empty,
    /// Directly owned tokens from one cohort install.
    Owned(Vec<dreamvm_term::ResidentLiteralAreaAdmission>),
    /// Tokens shared by the distinct outputs of one fused build.
    Shared(triomphe::Arc<std::cell::OnceCell<Vec<dreamvm_term::ResidentLiteralAreaAdmission>>>),
}

impl ProcessLiteralAreaAdmissionCustody {
    /// Retain move-only admissions from a direct cohort commit.
    #[doc(hidden)]
    pub fn from_owned(admissions: Vec<dreamvm_term::ResidentLiteralAreaAdmission>) -> Self {
        if admissions.is_empty() {
            Self::Empty
        } else {
            Self::Owned(admissions)
        }
    }

    /// Whether this custody carries no outstanding literal-area claim.
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    pub(super) fn into_shared(self) -> Option<SharedLiteralAreaAdmissions> {
        match self {
            Self::Empty => None,
            Self::Shared(shared) => Some(shared),
            Self::Owned(_) => {
                panic!("built term outputs only share preallocated admission custody")
            }
        }
    }
}

pub(super) type SharedLiteralAreaAdmissions =
    triomphe::Arc<std::cell::OnceCell<Vec<dreamvm_term::ResidentLiteralAreaAdmission>>>;

pub(super) fn commit_shared_literal_area_admissions(
    prepared: Option<SharedLiteralAreaAdmissions>,
    admissions: Vec<dreamvm_term::ResidentLiteralAreaAdmission>,
) -> Option<SharedLiteralAreaAdmissions> {
    if admissions.is_empty() {
        return None;
    }
    let prepared = prepared.expect("claim-capable imports preallocate their output custody");
    prepared
        .set(admissions)
        .expect("one fused install fills its fresh admission custody once");
    Some(prepared)
}

/// Why one opaque built tuple could not fill its unpublished output cohort.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ProcessBuiltTupleProjectionRejection {
    /// The built root did not remain a valid value in this process owner.
    Source(RegionSetTermRefRejection),
    /// The built root is not a direct tuple.
    NotTuple,
    /// The tuple does not have the exact prepared output arity.
    Arity {
        /// Exact number of caller-owned output slots.
        expected: usize,
        /// Tuple arity observed under the owner borrow.
        observed: usize,
    },
    /// One tuple child failed checked projection before publication.
    Projection(RegionSetTermProjectionRejection),
}

impl ProcessBuiltTerm {
    /// Words of this copied message that arrived as an attached fragment
    /// instead of on the receiver heap.
    #[doc(hidden)]
    #[must_use]
    pub fn fragment_words(&self) -> usize {
        self.fragment_words
    }

    /// Inspect the ordered output count before consuming its publication seat.
    #[doc(hidden)]
    #[must_use]
    pub fn cohort_len(&self) -> Option<usize> {
        self.cohort_outputs.as_ref().map(|words| words.len())
    }

    /// Normalize one unpublished output without losing its fragment or literal custody.
    ///
    /// A non-singleton cohort is returned unchanged.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete unpublished result"
    )]
    pub fn into_single_publication(mut self) -> Result<Self, Self> {
        if let Some(outputs) = &self.cohort_outputs {
            if outputs.len() != 1 {
                return Err(self);
            }
            self.word = outputs[0];
            self.cohort_outputs = None;
        }
        Ok(self)
    }

    /// Transfer every ordered output of the same completed graph transaction.
    ///
    /// # Errors
    /// A single-result transaction returns its original unpublished result.
    #[doc(hidden)]
    pub fn into_cohort(mut self) -> Result<ProcessBuiltTermCohort, Self> {
        if self.fragment_span.is_some() {
            return Err(self);
        }
        let Some(words) = self.cohort_outputs.take() else {
            return Err(self);
        };
        Ok(ProcessBuiltTermCohort {
            words,
            literal_area_admissions: self.literal_area_admissions.take(),
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Transfer the ordered output cohort and its attached source fragment.
    ///
    /// Keeping the two authorities together prevents a message installer from
    /// publishing its roots while losing the exact allocation span needed by
    /// literal release and GC incorporation.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the original unpublished cohort and span"
    )]
    pub fn into_cohort_and_fragment_span(
        mut self,
    ) -> Result<
        (
            ProcessBuiltTermCohort,
            Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
        ),
        Self,
    > {
        let Some(words) = self.cohort_outputs.take() else {
            return Err(self);
        };
        let fragment_span = self.fragment_span.take();
        Ok((
            ProcessBuiltTermCohort {
                words,
                literal_area_admissions: self.literal_area_admissions.take(),
                _thread_bound: core::marker::PhantomData,
            },
            fragment_span,
        ))
    }

    /// Fill the exact private holder slot owned by a scheduler publication
    /// partition.
    ///
    /// This method is guarded to the sole scheduler partition implementation
    /// and focused authority tests. It exposes no word by value.
    ///
    /// # Panics
    /// Panics if an ordered graph result, attached fragment, or literal-area
    /// admission bypasses its dedicated publication consumer.
    #[doc(hidden)]
    pub fn publish_into(self, slot: &mut ExecutionWord) {
        assert!(
            self.cohort_outputs.is_none(),
            "ordered results must publish through their cohort"
        );
        assert!(
            self.fragment_span.is_none(),
            "attached fragments must publish with their source custody"
        );
        assert!(
            self.literal_area_admissions.is_none(),
            "literal-area admissions must remain with the actual publication owner"
        );
        *slot = self.word;
    }

    /// Publish one mailbox value and transfer its attached fragment custody.
    ///
    /// The caller installs the returned receipt in the same Inbox carrier as
    /// this word before making that carrier visible.
    ///
    /// # Panics
    /// Panics if an ordered graph result bypasses its cohort consumer.
    #[doc(hidden)]
    pub fn publish_into_with_fragment_span(
        mut self,
        slot: &mut ExecutionWord,
    ) -> (
        Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
        ProcessLiteralAreaAdmissionCustody,
    ) {
        assert!(
            self.cohort_outputs.is_none(),
            "ordered results must publish through their cohort"
        );
        *slot = self.word;
        let literal_area_admissions = self.take_literal_area_admission_custody();
        (self.fragment_span, literal_area_admissions)
    }

    /// Transfer the exact imported-area custody to the next publication owner.
    #[doc(hidden)]
    pub fn take_literal_area_admission_custody(&mut self) -> ProcessLiteralAreaAdmissionCustody {
        self.literal_area_admissions.take().map_or(
            ProcessLiteralAreaAdmissionCustody::Empty,
            ProcessLiteralAreaAdmissionCustody::Shared,
        )
    }
}

/// Opaque ordered destination-owned results from one heap transaction.
///
/// The cohort is move-only and exposes no word, root identity, Fragment
/// owner, Store, or caller output slot. Consuming traversal retains the exact
/// input role order.
#[doc(hidden)]
#[must_use = "a built process term cohort must publish every ordered role"]
pub struct ProcessBuiltTermCohort {
    pub(super) words: Box<[ExecutionWord]>,
    pub(super) literal_area_admissions: Option<SharedLiteralAreaAdmissions>,
    pub(super) _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Allocation-free consuming traversal of one built process-term cohort.
#[doc(hidden)]
pub struct ProcessBuiltTermCohortIter {
    words: std::vec::IntoIter<ExecutionWord>,
    literal_area_admissions: Option<SharedLiteralAreaAdmissions>,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl ProcessBuiltTermCohort {
    /// Number of ordered roles produced by the atomic transaction.
    #[must_use]
    pub fn len(&self) -> usize {
        self.words.len()
    }

    /// Whether the committed cohort contains no roles.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// Consume the cohort into opaque destination-owned values in exact role
    /// order.
    #[must_use]
    pub fn into_values(self) -> ProcessBuiltTermCohortIter {
        ProcessBuiltTermCohortIter {
            words: self.words.into_vec().into_iter(),
            literal_area_admissions: self.literal_area_admissions,
            _thread_bound: core::marker::PhantomData,
        }
    }
}

impl Iterator for ProcessBuiltTermCohortIter {
    type Item = ProcessBuiltTerm;

    fn next(&mut self) -> Option<Self::Item> {
        self.words.next().map(|word| ProcessBuiltTerm {
            fragment_words: 0,
            fragment_span: None,
            cohort_outputs: None,
            literal_area_admissions: self.literal_area_admissions.clone(),
            word,
            _thread_bound: core::marker::PhantomData,
        })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.words.size_hint()
    }
}

impl core::fmt::Debug for ProcessBuiltTermCohort {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ProcessBuiltTermCohort")
            .field("len", &self.words.len())
            .finish_non_exhaustive()
    }
}

/// Irreversible publication of one directly constructed resident value.
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessRegionTermBuildCommit {
    built_result: ProcessBuiltTerm,
    /// Number of direct objects constructed by the transaction.
    pub constructed_objects: usize,
    /// Number of direct words constructed by the transaction.
    pub constructed_words: usize,
    /// A contained old owner panicked while retiring after publication.
    pub retirement_incident: bool,
}

/// Irreversible publication of one active-writable result.
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessRegionWritableAppendCommit {
    built_result: ProcessBuiltTerm,
    /// Source bits copied by a stale, pinned, or grown fallback.
    pub copied_bits: u64,
    /// A contained old owner panicked after publication.
    pub retirement_incident: bool,
}

impl ProcessRegionWritableAppendCommit {
    /// Consume the commit into its unpublished result and scalar observations.
    #[doc(hidden)]
    pub fn into_parts(self) -> (ProcessBuiltTerm, u64, bool) {
        (
            self.built_result,
            self.copied_bits,
            self.retirement_incident,
        )
    }
}

/// Irreversible fused activated-literal import and enclosing construction.
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessRegionModuleLiteralTermBuildCommit {
    built_result: ProcessBuiltTerm,
    /// Exact imported literal graph and vheap observation.
    pub report: RegionSetFragmentInstallReport,
    /// Number of direct objects constructed around the imported roles.
    pub constructed_objects: usize,
    /// Number of direct words constructed around the imported roles.
    pub constructed_words: usize,
    /// A contained old or literal-source owner panicked after publication.
    pub retirement_incident: bool,
}

impl ProcessRegionModuleLiteralTermBuildCommit {
    /// Consume the committed transaction into its unpublished result and report.
    pub fn into_parts(
        self,
    ) -> (
        ProcessBuiltTerm,
        RegionSetFragmentInstallReport,
        usize,
        usize,
        bool,
    ) {
        (
            self.built_result,
            self.report,
            self.constructed_objects,
            self.constructed_words,
            self.retirement_incident,
        )
    }
}

impl ProcessRegionTermBuildCommit {
    /// Consume the committed heap transaction into its unpublished result and
    /// scalar report.
    ///
    /// The scheduler is the sole production caller. It drops the complete root
    /// inventory first, then gives `built_result` to its private one-shot X0
    /// partition before making the resident runnable.
    #[doc(hidden)]
    pub fn into_parts(self) -> (ProcessBuiltTerm, usize, usize, bool) {
        (
            self.built_result,
            self.constructed_objects,
            self.constructed_words,
            self.retirement_incident,
        )
    }
}

impl ProcessRegionWritableAppendInstaller<'_, '_> {
    /// Publish one active-writable result and rewrite every admitted root.
    ///
    /// Every rejection returns the exact unconsumed tail. Root slots and all
    /// binary-vheap policy words remain unchanged until the RegionSet commits.
    ///
    /// # Errors
    ///
    /// Returns the exact unconsumed tail with its append-install rejection.
    pub fn install(
        self,
    ) -> Result<ProcessRegionWritableAppendCommit, ProcessRegionWritableAppendFailure> {
        let Self {
            mut heap,
            lease,
            mut roots,
            root_words,
            source_root_ordinal,
            tail,
            mode,
            _thread_bound: _,
        } = self;
        let base = heap.policy.region_set_binary_vheap_base();
        let commit = heap
            .region
            .owner_mut()
            .install_active_writable_append(
                lease,
                root_words,
                source_root_ordinal,
                tail,
                mode,
                base,
            )
            .map_err(|failure| ProcessRegionWritableAppendFailure {
                tail: failure.tail,
                rejection: failure.rejection,
            })?;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            debug_assert_eq!(rewritten.len(), roots.len());
            roots.publish_rewritten(heap.region.owner(), lease, rewritten);
        }
        heap.policy
            .account_constructed_words(commit.allocation_words);
        heap.policy.settle_region_set_binary_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        Ok(ProcessRegionWritableAppendCommit {
            built_result: ProcessBuiltTerm {
                fragment_words: 0,
                fragment_span: None,
                cohort_outputs: None,
                literal_area_admissions: None,
                word: commit.exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            copied_bits: commit.copied_bits,
            retirement_incident: commit.retirement_incident,
        })
    }
}

/// Prepared same-VM owned-value installation under one complete root cohort.
#[doc(hidden)]
pub struct ProcessRegionOwnedTermInstaller<'heap, 'roots> {
    pub(super) inner: ProcessRegionFragmentInstaller<'heap, 'roots>,
    pub(super) prepared: PreparedOwnedTerm,
}

/// Prepared complete-root writable append under one process heap borrow.
#[doc(hidden)]
pub struct ProcessRegionWritableAppendInstaller<'heap, 'roots> {
    heap: ProcessTermScope<'heap>,
    lease: &'heap SchedulerTermLease,
    roots: Rootset<'roots>,
    root_words: Box<[ExecutionWord]>,
    source_root_ordinal: usize,
    tail: OwnedBitstringBytes,
    mode: RegionSetWritableAppendMode,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Prepared ordered activated-literal batch under one complete root inventory.
#[doc(hidden)]
pub struct ProcessRegionModuleLiteralBatchInstaller<'heap, 'roots> {
    pub(super) inner: ProcessRegionFragmentInstaller<'heap, 'roots>,
    pub(super) prepared: PreparedModuleLiteralValueBatch,
}

/// Prepared same-VM owned-value cohort under one complete root inventory.
#[doc(hidden)]
pub struct ProcessRegionOwnedTermCohortInstaller<'heap, 'roots, 'outputs> {
    pub(super) inner: ProcessRegionFragmentInstaller<'heap, 'roots>,
    pub(super) prepared: PreparedOwnedTermCohort,
    pub(super) output_slots: &'outputs mut [ExecutionWord],
}

/// Prepared multi-backing owned import under one complete root inventory.
#[doc(hidden)]
pub struct ProcessRegionOwnedTermImportBatchInstaller<'heap, 'roots, 'outputs> {
    pub(super) inner: ProcessRegionFragmentInstaller<'heap, 'roots>,
    pub(super) prepared: PreparedOwnedTermImportBatch,
    pub(super) output_slots: &'outputs mut [ExecutionWord],
}

impl<'heap, 'roots> ProcessRegionTermBuilder<'heap, 'roots> {
    /// Apply the receiver's original fit to this exact prepared incoming build.
    #[doc(hidden)]
    #[must_use]
    pub fn with_incoming_message_allocation(
        mut self,
        allocation: Option<dreamvm_term::RegionSetIncomingMessageAllocation>,
    ) -> Self {
        self.prepared = self.prepared.with_incoming_message_allocation(allocation);
        self
    }

    /// Publish one prepared value into an unpublished resident slot.
    ///
    /// Semantic construction and atom resolution completed during preparation.
    /// A successful RegionSet swap is followed only by infallible old-root,
    /// policy, and result-slot assignments. Every rejection leaves all holder
    /// slots and all five binary-vheap policy words unchanged.
    ///
    /// # Errors
    ///
    /// Returns the exact term-build rejection before the RegionSet replacement
    /// is published; roots and all five policy words remain unchanged.
    pub fn build(self) -> Result<ProcessRegionTermBuildCommit, RegionSetTermBuildRejection> {
        self.build_inner(None, None)
    }

    /// Build an incoming mailbox payload after reserving its exact attached
    /// fragment seat and visiting internal references before owner commit.
    #[doc(hidden)]
    pub fn build_message_with_fragment_slot_and_ref_events(
        self,
        reserve_fragment_slot: &mut dyn FnMut() -> Result<(), RegionSetTermBuildRejection>,
        ref_events: Option<&mut dyn FnMut([u32; 3])>,
    ) -> Result<ProcessRegionTermBuildCommit, RegionSetTermBuildRejection> {
        self.build_inner(
            None,
            Some(PreparedBuildRefEvents::Message {
                reserve_fragment_slot,
                ref_events,
                first_tuple_child: false,
            }),
        )
    }

    /// Build an incoming payload and token pair, visiting only payload refs.
    #[doc(hidden)]
    pub fn build_message_pair_with_fragment_slot_and_ref_events(
        self,
        reserve_fragment_slot: &mut dyn FnMut() -> Result<(), RegionSetTermBuildRejection>,
        ref_events: Option<&mut dyn FnMut([u32; 3])>,
    ) -> Result<ProcessRegionTermBuildCommit, RegionSetTermBuildRejection> {
        self.build_inner(
            None,
            Some(PreparedBuildRefEvents::Message {
                reserve_fragment_slot,
                ref_events,
                first_tuple_child: true,
            }),
        )
    }

    /// Visit the first payload in an ordinary deferred aggregate before its
    /// candidate owner commits. A missing callback keeps `build()` fast.
    #[doc(hidden)]
    pub fn build_tuple_payload_with_ref_events(
        self,
        ref_events: &mut dyn FnMut([u32; 3]),
    ) -> Result<ProcessRegionTermBuildCommit, RegionSetTermBuildRejection> {
        self.build_inner(None, Some(PreparedBuildRefEvents::TuplePayload(ref_events)))
    }

    /// Publish one prepared value and refresh active yielding-map semantics.
    ///
    /// This purpose-private sibling is used only when the complete admitted
    /// root inventory retains a lexical yielding-map snapshot. The refresh
    /// runs after a successful owner replacement and after every admitted root
    /// slot has been rewritten. A rejected build publishes nothing and never
    /// consumes the post-rewrite semantic authority.
    #[doc(hidden)]
    pub fn build_with_lexical_yielding_map_refresh(
        self,
        post_rewrite: ProcessRegionPostCollection<'roots>,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
    ) -> Result<ProcessRegionTermBuildCommit, RegionSetTermBuildRejection> {
        self.build_inner(Some((post_rewrite, capability)), None)
    }

    fn build_inner(
        self,
        mut post_rewrite: Option<(
            ProcessRegionPostCollection<'roots>,
            &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        )>,
        ref_events: Option<PreparedBuildRefEvents<'_, '_>>,
    ) -> Result<ProcessRegionTermBuildCommit, RegionSetTermBuildRejection> {
        let Self {
            mut heap,
            lease,
            mut roots,
            root_words,
            prepared,
            _thread_bound: _,
        } = self;
        let base = heap.policy.region_set_binary_vheap_base();
        let flat_merge = roots.take_flat_merge_refresh().or_else(|| {
            post_rewrite
                .as_mut()
                .and_then(|(post, _)| post.take_flat_merge_refresh())
        });
        let commit = match ref_events {
            Some(PreparedBuildRefEvents::Message {
                reserve_fragment_slot,
                ref_events,
                first_tuple_child: true,
            }) => heap
                .region
                .owner_mut()
                .install_prepared_message_pair_term_build(
                    lease,
                    root_words,
                    base,
                    prepared,
                    reserve_fragment_slot,
                    ref_events,
                    flat_merge,
                )?,
            Some(PreparedBuildRefEvents::Message {
                reserve_fragment_slot,
                ref_events,
                first_tuple_child: false,
            }) => heap
                .region
                .owner_mut()
                .install_prepared_message_term_build(
                    lease,
                    root_words,
                    base,
                    prepared,
                    reserve_fragment_slot,
                    ref_events,
                    flat_merge,
                )?,
            Some(PreparedBuildRefEvents::TuplePayload(ref_events)) => heap
                .region
                .owner_mut()
                .install_prepared_tuple_payload_ref_term_build(
                    lease, root_words, base, prepared, ref_events, flat_merge,
                )?,
            None => heap
                .region
                .owner_mut()
                .install_prepared_term_build_with_flat_merge_refresh(
                    lease, root_words, base, prepared, flat_merge,
                )?,
        };
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            let complete_root_count = roots.len();
            debug_assert!(rewritten.len() >= complete_root_count);
            roots.publish_rewritten(heap.region.owner(), lease, rewritten);
            if let Some((post_rewrite, capability)) = post_rewrite {
                post_rewrite.run(
                    heap.region.owner(),
                    lease,
                    Some(capability),
                    &rewritten[..complete_root_count],
                );
            }
        }
        heap.policy
            .account_constructed_words(commit.allocation_words);
        heap.policy.settle_region_set_binary_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        #[cfg(feature = "test-observability")]
        let injected_retirement_incident = commit.rewritten_existing_roots.is_some()
            && take_test_process_region_term_build_retirement_incident();
        #[cfg(not(feature = "test-observability"))]
        let injected_retirement_incident = false;
        let retirement_incident = commit.retirement_incident || injected_retirement_incident;
        Ok(ProcessRegionTermBuildCommit {
            built_result: ProcessBuiltTerm {
                fragment_words: commit.fragment_words,
                fragment_span: commit.fragment_span,
                cohort_outputs: commit.cohort_outputs,
                literal_area_admissions: None,
                word: commit.exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            constructed_objects: commit.constructed_objects,
            constructed_words: commit.constructed_words,
            retirement_incident,
        })
    }

    /// Construct one result and immediately transfer it to detached ownership.
    ///
    /// The built word never crosses this lower transaction as a raw word or an
    /// intermediate [`ProcessBuiltTerm`]. Complete-root rewrites and heap
    /// policy publication happen exactly once under the admitted inventory and
    /// scheduler lease. Reply publication remains the caller's later terminal.
    ///
    /// # Errors
    ///
    /// A `Build` rejection is source-conserving and retryable. A `Detach`
    /// rejection happens after the resident owner swap and therefore requires
    /// fatal containment by the scheduler; no detached result was published.
    ///
    /// # Panics
    ///
    /// Panics if the supplied cancellation slot already owns another detach.
    pub fn build_detached(
        self,
        retirement: &mut Option<ProcessOwnedTermCohortDetachCancellation>,
    ) -> Result<(DetachedTerm, usize, usize, bool), ProcessDetachedTermBuildFailure> {
        assert!(
            retirement.is_none(),
            "one build owns one detach cancellation"
        );
        let Self {
            mut heap,
            lease,
            mut roots,
            root_words,
            prepared,
            _thread_bound: _,
        } = self;
        let base = heap.policy.region_set_binary_vheap_base();
        let commit = heap
            .region
            .owner_mut()
            .install_prepared_term_build(lease, root_words, base, prepared)
            .map_err(ProcessDetachedTermBuildFailure::Build)?;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            let complete_root_count = roots.len();
            debug_assert!(rewritten.len() >= complete_root_count);
            roots.publish_rewritten(heap.region.owner(), lease, rewritten);
        }
        heap.policy
            .account_constructed_words(commit.allocation_words);
        heap.policy.settle_region_set_binary_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        let mut fragment_retirement = None;
        let detached = heap.region.owner_mut().detach_term(
            lease,
            commit.exported_root,
            &mut fragment_retirement,
        );
        if let Some(detach) = fragment_retirement {
            assert!(
                retirement.is_none(),
                "one build owns one detach cancellation"
            );
            *retirement =
                Some(ProcessOwnedTermCohortDetachCancellation::from_fragment_detach(detach));
        }
        let detached = detached
            .result
            .map_err(ProcessDetachedTermBuildFailure::Detach)?;
        Ok((
            detached,
            commit.constructed_objects,
            commit.constructed_words,
            commit.retirement_incident,
        ))
    }
}

impl ProcessRegionModuleLiteralTermBuildInstaller<'_, '_> {
    /// Commit the literal import and enclosing result through one owner swap.
    ///
    /// All failures occur before publication. After the term kernel commits,
    /// complete-root rewrites, all five binary-vheap policy assignments, and
    /// construction of the opaque result are allocation-free and infallible.
    ///
    /// # Errors
    ///
    /// Returns the exact prepublication literal-import or build failure while
    /// every root and all five policy words remain unchanged.
    pub fn install(
        self,
    ) -> Result<ProcessRegionModuleLiteralTermBuildCommit, RegionSetFragmentInstallFailure> {
        let Self {
            mut heap,
            lease,
            mut roots,
            root_words,
            prepared,
            _thread_bound: _,
        } = self;
        let literal_area_admission_cell = heap
            .prepare_shared_literal_area_admissions(prepared.may_admit_literal_area_admissions())?;
        let base = heap.policy.region_set_binary_vheap_base();
        let RegionSetImportedTermBuildCommit {
            cohort_outputs,
            rewritten_existing_roots,
            exported_root,
            fragment_words: _,
            fragment_span: _,
            report,
            constructed_objects,
            constructed_words,
            allocation_words,
            retirement_incident,
            literal_area_admissions,
        } = heap
            .region
            .owner_mut()
            .install_prepared_same_vm_module_literal_term_build(
                lease, root_words, prepared, base,
            )?;
        roots.publish_rewritten(heap.region.owner(), lease, &rewritten_existing_roots);
        heap.policy.account_constructed_words(allocation_words);
        heap.policy.settle_region_set_install_report(&report);
        Ok(ProcessRegionModuleLiteralTermBuildCommit {
            built_result: ProcessBuiltTerm {
                fragment_words: 0,
                fragment_span: None,
                cohort_outputs,
                literal_area_admissions: commit_shared_literal_area_admissions(
                    literal_area_admission_cell,
                    literal_area_admissions,
                ),
                word: exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            report,
            constructed_objects,
            constructed_words,
            retirement_incident,
        })
    }
}

impl ProcessRegionOwnedTermTermBuildInstaller<'_, '_> {
    /// Apply the receiver's original fit to this exact prepared incoming build.
    #[doc(hidden)]
    #[must_use]
    pub fn with_incoming_message_allocation(
        mut self,
        allocation: Option<dreamvm_term::RegionSetIncomingMessageAllocation>,
    ) -> Self {
        self.prepared = self.prepared.with_incoming_message_allocation(allocation);
        self
    }

    /// Commit the owned-role import and enclosing result through one swap.
    ///
    /// After the term kernel commits, complete-root rewrites, all five
    /// binary-vheap policy assignments, and construction of the opaque result
    /// are allocation-free and infallible.
    ///
    /// # Errors
    ///
    /// Returns the exact prepublication import or build failure while every
    /// root and all five policy words remain unchanged.
    pub fn install(self) -> Result<ProcessRegionTermBuildCommit, RegionSetFragmentInstallFailure> {
        self.install_inner(None)
    }

    #[doc(hidden)]
    pub fn install_message_with_fragment_slot_and_ref_events(
        self,
        reserve_fragment_slot: &mut dyn FnMut() -> Result<(), RegionSetTermBuildRejection>,
        ref_events: Option<&mut dyn FnMut([u32; 3])>,
    ) -> Result<ProcessRegionTermBuildCommit, RegionSetFragmentInstallFailure> {
        self.install_inner(Some(PreparedBuildRefEvents::Message {
            reserve_fragment_slot,
            ref_events,
            first_tuple_child: false,
        }))
    }

    /// Visit the selected payload of an ordinary owned deferred aggregate
    /// before the fused import and build publishes its candidate owner.
    #[doc(hidden)]
    pub fn install_tuple_payload_with_ref_events(
        self,
        ref_events: &mut dyn FnMut([u32; 3]),
    ) -> Result<ProcessRegionTermBuildCommit, RegionSetFragmentInstallFailure> {
        self.install_inner(Some(PreparedBuildRefEvents::TuplePayload(ref_events)))
    }

    fn install_inner(
        self,
        ref_events: Option<PreparedBuildRefEvents<'_, '_>>,
    ) -> Result<ProcessRegionTermBuildCommit, RegionSetFragmentInstallFailure> {
        let Self {
            mut heap,
            lease,
            mut roots,
            root_words,
            prepared,
            _thread_bound: _,
        } = self;
        let literal_area_admission_cell = heap
            .prepare_shared_literal_area_admissions(prepared.may_admit_literal_area_admissions())?;
        let base = heap.policy.region_set_binary_vheap_base();
        let flat_merge = roots.take_flat_merge_refresh();
        let RegionSetImportedTermBuildCommit {
            cohort_outputs,
            rewritten_existing_roots,
            exported_root,
            fragment_words,
            fragment_span,
            report,
            constructed_objects,
            constructed_words,
            allocation_words,
            retirement_incident,
            literal_area_admissions,
        } = match ref_events {
            Some(PreparedBuildRefEvents::Message {
                reserve_fragment_slot,
                ref_events,
                ..
            }) => heap
                .region
                .owner_mut()
                .install_prepared_message_owned_term_term_build(
                    lease,
                    root_words,
                    prepared,
                    base,
                    reserve_fragment_slot,
                    ref_events,
                    flat_merge,
                )?,
            Some(PreparedBuildRefEvents::TuplePayload(ref_events)) => heap
                .region
                .owner_mut()
                .install_prepared_tuple_payload_owned_term_term_build(
                    lease, root_words, prepared, base, ref_events, flat_merge,
                )?,
            None => heap
                .region
                .owner_mut()
                .install_prepared_same_vm_owned_term_term_build_with_flat_merge_refresh(
                    lease, root_words, prepared, base, flat_merge,
                )?,
        };
        roots.publish_rewritten(heap.region.owner(), lease, &rewritten_existing_roots);
        heap.policy.account_constructed_words(allocation_words);
        heap.policy.settle_region_set_install_report(&report);
        Ok(ProcessRegionTermBuildCommit {
            built_result: ProcessBuiltTerm {
                fragment_words,
                fragment_span,
                cohort_outputs,
                literal_area_admissions: commit_shared_literal_area_admissions(
                    literal_area_admission_cell,
                    literal_area_admissions,
                ),
                word: exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            constructed_objects,
            constructed_words,
            retirement_incident,
        })
    }
}

impl ProcessRegionRecoverableOwnedTermTermBuildInstaller<'_, '_> {
    /// Commit one cloned destination preparation into an unpublished result.
    ///
    /// An install rejection returns the exact original roles and plan. A
    /// successful swap retires those retry copies under panic containment and
    /// folds that observation into the commit's retirement incident.
    ///
    /// # Errors
    ///
    /// Returns the original roles and plan with the destination-install rejection.
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact move-only roles and plan without allocating"
    )]
    pub fn install_recoverable(
        self,
    ) -> Result<ProcessRegionTermBuildCommit, ProcessRecoverableOwnedTermInstallFailure> {
        let (mut commit, owned, plan) = self.install_retaining_recipe()?;
        let incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop((owned, plan));
        }))
        .err();
        if let Some(incident) = incident {
            core::mem::forget(incident);
            commit.retirement_incident = true;
        }
        Ok(commit)
    }

    /// Commit while returning the unchanged original recipe for caller cleanup.
    /// The caller must retire these source owners after its lease ends.
    ///
    /// # Errors
    /// Returns the unchanged recipe with the destination-install rejection.
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the exact move-only recipe"
    )]
    pub fn install_retaining_recipe(
        self,
    ) -> Result<
        (
            ProcessRegionTermBuildCommit,
            Vec<OwnedTerm>,
            PreparedTermBuildPlan,
        ),
        ProcessRecoverableOwnedTermInstallFailure,
    > {
        let Self {
            mut heap,
            lease,
            mut roots,
            root_words,
            prepared,
            retry_owned,
            retry_plan,
            _thread_bound: _,
        } = self;
        let literal_area_admission_cell = match heap
            .prepare_shared_literal_area_admissions(prepared.may_admit_literal_area_admissions())
        {
            Ok(cell) => cell,
            Err(failure) => {
                return Err(ProcessRecoverableOwnedTermInstallFailure {
                    owned: retry_owned,
                    plan: retry_plan,
                    failure,
                });
            }
        };
        let base = heap.policy.region_set_binary_vheap_base();
        let RegionSetImportedTermBuildCommit {
            cohort_outputs,
            rewritten_existing_roots,
            exported_root,
            fragment_words,
            fragment_span,
            report,
            constructed_objects,
            constructed_words,
            allocation_words,
            retirement_incident,
            literal_area_admissions,
        } = match heap
            .region
            .owner_mut()
            .install_prepared_same_vm_owned_term_term_build_with_flat_merge_refresh(
                lease,
                root_words,
                prepared,
                base,
                roots.take_flat_merge_refresh(),
            ) {
            Ok(commit) => commit,
            Err(failure) => {
                return Err(ProcessRecoverableOwnedTermInstallFailure {
                    owned: retry_owned,
                    plan: retry_plan,
                    failure,
                });
            }
        };
        roots.publish_rewritten(heap.region.owner(), lease, &rewritten_existing_roots);
        heap.policy.account_constructed_words(allocation_words);
        heap.policy.settle_region_set_install_report(&report);
        Ok((
            ProcessRegionTermBuildCommit {
                built_result: ProcessBuiltTerm {
                    fragment_words,
                    fragment_span,
                    cohort_outputs,
                    literal_area_admissions: commit_shared_literal_area_admissions(
                        literal_area_admission_cell,
                        literal_area_admissions,
                    ),
                    word: exported_root,
                    _thread_bound: core::marker::PhantomData,
                },
                constructed_objects,
                constructed_words,
                retirement_incident,
            },
            retry_owned,
            retry_plan,
        ))
    }

    /// Commit one cloned destination preparation, detach its enclosing result,
    /// and publish exact immutable ownership.
    ///
    /// The caller's original owned roles and semantic plan remain untouched
    /// until the RegionSet swap succeeds. An install rejection therefore
    /// returns that exact recipe. Once the swap commits, detach or immutable
    /// publication failure is terminal and the recipe is retired rather than
    /// offered for a replay.
    ///
    /// # Errors
    ///
    /// Returns `Install` with the exact retry recipe before publication, or a
    /// postcommit `Detach`/`Publication` failure requiring fatal containment.
    ///
    /// # Panics
    ///
    /// Panics if the supplied cancellation slot already owns another detach.
    #[allow(
        clippy::result_large_err,
        reason = "precommit rejection retains the exact move-only roles and plan without allocating"
    )]
    pub fn build_owned(
        self,
        retirement: &mut Option<ProcessOwnedTermCohortDetachCancellation>,
    ) -> Result<(OwnedTerm, usize, usize, bool), ProcessRecoverableOwnedTermBuildFailure> {
        assert!(
            retirement.is_none(),
            "one build owns one detach cancellation"
        );
        let Self {
            mut heap,
            lease,
            mut roots,
            root_words,
            prepared,
            retry_owned,
            retry_plan,
            _thread_bound: _,
        } = self;
        let base = heap.policy.region_set_binary_vheap_base();
        let RegionSetImportedTermBuildCommit {
            cohort_outputs: _,
            rewritten_existing_roots,
            exported_root,
            fragment_words: _,
            fragment_span: _,
            report,
            constructed_objects,
            constructed_words,
            allocation_words,
            retirement_incident,
            literal_area_admissions,
        } = match heap
            .region
            .owner_mut()
            .install_prepared_same_vm_owned_term_term_build_with_flat_merge_refresh(
                lease,
                root_words,
                prepared,
                base,
                roots.take_flat_merge_refresh(),
            ) {
            Ok(commit) => commit,
            Err(failure) => {
                return Err(ProcessRecoverableOwnedTermBuildFailure::Install {
                    owned: retry_owned,
                    plan: retry_plan,
                    failure,
                });
            }
        };
        roots.publish_rewritten(heap.region.owner(), lease, &rewritten_existing_roots);
        heap.policy.account_constructed_words(allocation_words);
        heap.policy.settle_region_set_install_report(&report);
        drop((retry_owned, retry_plan));
        // Keep admitted source ownership through detachment into the returned
        // OwnedTerm. A later process import acquires its own claim or copies.
        let _literal_area_admissions = literal_area_admissions;
        let mut fragment_retirement = None;
        let detached =
            heap.region
                .owner_mut()
                .detach_term(lease, exported_root, &mut fragment_retirement);
        if let Some(detach) = fragment_retirement {
            assert!(
                retirement.is_none(),
                "one build owns one detach cancellation"
            );
            *retirement =
                Some(ProcessOwnedTermCohortDetachCancellation::from_fragment_detach(detach));
        }
        let detached =
            detached
                .result
                .map_err(|failure| ProcessRecoverableOwnedTermBuildFailure::Detach {
                    failure,
                    retirement_incident,
                })?;
        let owned = detached.into_owned().map_err(|failure| {
            ProcessRecoverableOwnedTermBuildFailure::Publication {
                failure,
                retirement_incident,
            }
        })?;
        Ok((
            owned,
            constructed_objects,
            constructed_words,
            retirement_incident,
        ))
    }

    /// Commit while deliberately retiring the retry recipe after publication.
    ///
    /// Existing process-owned recipe terminals use this compatibility shape.
    /// New move-only send sources use [`Self::build_owned`] so installation
    /// capacity failures can return the exact recipe.
    ///
    /// # Errors
    ///
    /// Returns a destination-install rejection before publishing the result.
    pub fn install(self) -> Result<ProcessRegionTermBuildCommit, RegionSetFragmentInstallFailure> {
        let Self {
            heap,
            lease,
            roots,
            root_words,
            prepared,
            retry_owned,
            retry_plan,
            _thread_bound: _,
        } = self;
        drop((retry_owned, retry_plan));
        ProcessRegionOwnedTermTermBuildInstaller {
            heap,
            lease,
            roots,
            root_words,
            prepared,
            _thread_bound: core::marker::PhantomData,
        }
        .install()
    }
}

/// A preflighted receiver tail lent inside the original arrival transaction.
/// No current words are available until the original staged commit is consumed.
#[doc(hidden)]
pub struct ProcessGraphCopyCommitLoan<'a> {
    term: dreamvm_term::RegionSetGraphCopyCommitLoan<'a>,
    committed_allocation_words: &'a mut u64,
    binary_vheap_policy: &'a mut ProcessBinaryVHeapPolicy,
}

/// One same-owner queue conversion under its original process heap loan.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "the common fit result keeps its commit loan inline without a hot-path allocation"
)]
pub enum ProcessSameOwnerMessageConversionAttempt<'a> {
    Fit(ProcessGraphCopyCommitLoan<'a>),
    NeedsInventory(PreparedProcessSameOwnerMessageConversion),
}

/// Opaque expanded copy held only until the original candidate's complete
/// root inventory and carrier admission have joined the same transaction.
#[doc(hidden)]
#[must_use = "the original message remains unchanged until this copy installs or retires"]
pub struct PreparedProcessSameOwnerMessageConversion {
    term: dreamvm_term::PreparedRegionSetSameOwnerMessageConversion,
}

impl PreparedProcessSameOwnerMessageConversion {
    /// OTP copied words for one original message role, independent of placement.
    /// `None` leaves unsupported signal shapes to their original fallback.
    #[doc(hidden)]
    pub fn message_copy_words(&self, role: usize) -> Option<usize> {
        self.term.message_copy_words(role)
    }

    #[doc(hidden)]
    pub fn fragment_words(&self) -> usize {
        self.term.fragment_words()
    }

    #[doc(hidden)]
    pub fn requires_fragment_slot(&self) -> bool {
        self.term.requires_fragment_slot()
    }
}

impl ProcessGraphCopyCommitLoan<'_> {
    /// OTP copied words for one original message role, independent of placement.
    /// `None` leaves unsupported signal shapes to their original fallback.
    #[doc(hidden)]
    pub fn message_copy_words(&self, role: usize) -> Option<usize> {
        self.term.message_copy_words(role)
    }

    /// Whether the prepared result owns attached Fragment allocations.
    #[doc(hidden)]
    pub fn requires_fragment_slot(&self) -> bool {
        self.term.requires_fragment_slot()
    }

    /// Semantic words retained by the prepared attached Fragment.
    #[doc(hidden)]
    pub fn fragment_words(&self) -> usize {
        self.term.fragment_words()
    }

    /// Commit and account the staged receiver graph without allocating.
    /// # Errors
    /// Returns original publication refusal before writing any destination word.
    pub fn commit(self) -> Result<ProcessBuiltTerm, RegionSetTermBuildRejection> {
        self.commit_with_fragment_slot(|| Ok(()))
    }

    /// Admit exact Fragment custody before committing the copied tail.
    /// Heap placements skip the callback.
    /// # Errors
    /// Returns reservation or term publication refusal before the first write.
    #[doc(hidden)]
    pub fn commit_with_fragment_slot(
        self,
        reserve_fragment_slot: impl FnOnce() -> Result<(), RegionSetTermBuildRejection>,
    ) -> Result<ProcessBuiltTerm, RegionSetTermBuildRejection> {
        let Self {
            term,
            committed_allocation_words,
            binary_vheap_policy,
        } = self;
        let commit = term.commit_with_fragment_slot(reserve_fragment_slot)?;
        *committed_allocation_words = committed_allocation_words
            .saturating_add(u64::try_from(commit.allocation_words).unwrap_or(u64::MAX));
        *binary_vheap_policy = binary_vheap_policy.with_imported_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        Ok(ProcessBuiltTerm {
            fragment_words: commit.fragment_words,
            fragment_span: commit.fragment_span,
            word: commit.exported_root,
            cohort_outputs: commit.cohort_outputs,
            literal_area_admissions: None,
            _thread_bound: core::marker::PhantomData,
        })
    }
}

impl ProcessTermScope<'_> {
    /// Prepare one binary-match cohort while borrowing its exact original source.
    ///
    /// # Errors
    /// Rejects source or tail preparation before heap mutation. The inner error
    /// retains the original command refusal; a capacity miss retains its plan.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        clippy::result_large_err,
        reason = "the original prepared capacity miss remains move-only and inline"
    )]
    pub fn try_binary_match_source_tail_build<E>(
        &mut self,
        lease: &SchedulerTermLease,
        word: dreamvm_term::ExecutionWord,
        prepare: impl for<'source> FnOnce(
            Result<
                Option<dreamvm_term::ResidentBinaryMatchSource<'source>>,
                dreamvm_term::RegionSetTermBuildRejection,
            >,
        ) -> Result<
            dreamvm_term::PreparedResidentBinaryMatchCompletion,
            E,
        >,
    ) -> Result<
        Result<Option<ProcessRegionTermTailBuildAttempt>, E>,
        dreamvm_term::RegionSetTermBuildRejection,
    > {
        let base = self.policy.region_set_binary_vheap_base();
        match self
            .region
            .owner_mut()
            .try_binary_match_source_tail_build(lease, word, base, prepare)?
        {
            Err(error) => Ok(Err(error)),
            Ok(None) => Ok(Ok(None)),
            Ok(Some(Err((identity, plan, local_roots)))) => {
                Ok(Ok(Some(ProcessRegionTermTailBuildAttempt::NeedsInventory(
                    PreparedProcessRegionTermTailBuild {
                        identity,
                        local_roots,
                        plan,
                    },
                ))))
            }
            Ok(Some(Ok(commit))) => {
                self.policy
                    .account_constructed_words(commit.allocation_words);
                self.policy.settle_region_set_binary_usage(
                    commit.replacement_young_binary_words,
                    commit.replacement_old_binary_words,
                );
                Ok(Ok(Some(ProcessRegionTermTailBuildAttempt::Appended(
                    ProcessBuiltTerm {
                        fragment_words: 0,
                        fragment_span: None,
                        cohort_outputs: commit.cohort_outputs,
                        literal_area_admissions: None,
                        word: commit.exported_root,
                        _thread_bound: core::marker::PhantomData,
                    },
                ))))
            }
        }
    }
}

#[cfg(test)]
mod single_publication_tests {
    use super::*;

    #[test]
    fn normalization_preserves_singletons_and_refuses_other_arities() {
        let proof = dreamvm_term::execution_word_proof();
        let seven = proof.small(7).unwrap();
        let nine = proof.small(9).unwrap();
        let make = |outputs: Option<Box<[ExecutionWord]>>| ProcessBuiltTerm {
            word: seven,
            fragment_words: 0,
            fragment_span: None,
            cohort_outputs: outputs,
            literal_area_admissions: Some(triomphe::Arc::new(std::cell::OnceCell::new())),
            _thread_bound: core::marker::PhantomData,
        };
        for words in [
            Box::new([]) as Box<[ExecutionWord]>,
            Box::new([seven, nine]),
        ] {
            let expected = words.clone();
            let Err(result) = make(Some(words)).into_single_publication() else {
                panic!("other arities are refused");
            };
            assert_eq!(result.cohort_outputs.as_deref(), Some(expected.as_ref()));
            assert_eq!(result.word, seven);
            assert!(result.literal_area_admissions.is_some());
        }
        for (outputs, expected) in [
            (None, seven),
            (Some(Box::new([nine]) as Box<[ExecutionWord]>), nine),
        ] {
            let Ok(result) = make(outputs).into_single_publication() else {
                panic!("one output is accepted");
            };
            assert!(result.cohort_outputs.is_none());
            let mut slot = proof.nil();
            let (span, admissions) = result.publish_into_with_fragment_span(&mut slot);
            assert!(span.is_none());
            assert!(!admissions.is_empty());
            assert_eq!(slot, expected);
        }
    }
}
