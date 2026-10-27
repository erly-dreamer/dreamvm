//! Map update points, semantic pairs, snapshots and portable hashing in a process scope.

use super::*;

impl ProcessTermScope<'_> {
    /// Build a large canonical map from transient resident pins without moving.
    /// The first pin is the result placeholder, followed by key/value pairs.
    ///
    /// # Errors
    /// Refusal preserves the retained producer cohort and process policy.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn try_build_ordered_hamt_map(
        &mut self,
        lease: &SchedulerTermLease,
        pins: Vec<RegionSetPinnedTerm>,
        hashes: &[u64],
    ) -> Result<
        Option<ProcessBuiltTerm>,
        ProcessRegionMapUpdatePointFailure<core::convert::Infallible>,
    > {
        use ProcessRegionMapUpdatePointFailure as Failure;
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(|rejection| Failure::TermDomain {
                rejection,
                promotion: None,
            })?;
        if self.is_encode_fenced() {
            return Err(Failure::Prepare {
                rejection: dreamvm_term::RegionSetMapUpdatePointRejection::EncodeFenced,
                promotion: None,
            });
        }
        let roots = self
            .region
            .owner()
            .combine_complete_roots_and_pins(&identity, 0, core::iter::empty(), pins)
            .map_err(|_| Failure::RootScratchAllocationFailure { promotion: None })?;
        if roots.len() != hashes.len().saturating_mul(2).saturating_add(1) {
            return Err(Failure::CommitInvariant { promotion: None });
        }
        let mut pairs = Vec::new();
        pairs
            .try_reserve_exact(hashes.len())
            .map_err(|_| Failure::RootScratchAllocationFailure { promotion: None })?;
        pairs.extend((0..hashes.len()).map(|pair| (pair * 2 + 1, pair * 2 + 2)));
        let baseline = self.policy.region_set_binary_vheap_base();
        let Some(commit) = self
            .region
            .owner_mut()
            .install_ordered_hamt_map(lease, roots, 0, &pairs, hashes, false, baseline)
            .map_err(|rejection| Failure::Prepare {
                rejection,
                promotion: None,
            })?
        else {
            return Ok(None);
        };
        let dreamvm_term::RegionSetMapUpdatePointCommit::Changed {
            rewritten_existing_roots,
            result_root_ordinal,
            replacement_young_binary_words,
            replacement_old_binary_words,
            allocation_words,
            retirement_incident,
            ..
        } = commit
        else {
            unreachable!("a fresh HAMT build changes its placeholder");
        };
        debug_assert!(!retirement_incident, "a nonmoving append retires no heap");
        self.policy.account_constructed_words(allocation_words);
        self.policy.settle_region_set_binary_usage(
            replacement_young_binary_words,
            replacement_old_binary_words,
        );
        Ok(Some(ProcessBuiltTerm {
            fragment_words: 0,
            fragment_span: None,
            cohort_outputs: None,
            literal_area_admissions: None,
            word: rewritten_existing_roots[result_root_ordinal],
            _thread_bound: core::marker::PhantomData,
        }))
    }

    /// Complete a canonical map build under the original full root inventory.
    ///
    /// # Errors
    /// Inventory, source and allocation refusal precede publication.
    #[doc(hidden)]
    #[allow(clippy::result_large_err, clippy::type_complexity)]
    pub fn build_ordered_hamt_map_with_inventory<'roots, Retained, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        hashes: &[u64],
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, Retained, usize, Box<[(usize, usize)]>),
            InventoryError,
        >,
    ) -> Result<(Retained, bool), ProcessRegionMapUpdatePointFailure<InventoryError>> {
        use ProcessRegionMapUpdatePointFailure as Failure;
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(|rejection| Failure::TermDomain {
                rejection,
                promotion: None,
            })?;
        if self.is_encode_fenced() {
            return Err(Failure::Prepare {
                rejection: dreamvm_term::RegionSetMapUpdatePointRejection::EncodeFenced,
                promotion: None,
            });
        }
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let (mut roots, retained, target, pairs) =
            build(&mut admission).map_err(|rejection| Failure::Inventory {
                rejection,
                promotion: None,
            })?;
        drop(admission);
        let words = exact_root_scratch(roots.len(), roots.iter())
            .ok_or(Failure::RootScratchAllocationFailure { promotion: None })?;
        let baseline = self.policy.region_set_binary_vheap_base();
        let commit = self
            .region
            .owner_mut()
            .install_ordered_hamt_map(
                lease,
                words.into_boxed_slice(),
                target,
                &pairs,
                hashes,
                true,
                baseline,
            )
            .map_err(|rejection| Failure::Prepare {
                rejection,
                promotion: None,
            })?
            .expect("a complete inventory admits moving HAMT construction");
        let dreamvm_term::RegionSetMapUpdatePointCommit::Changed {
            rewritten_existing_roots,
            replacement_young_binary_words,
            replacement_old_binary_words,
            allocation_words,
            retirement_incident,
            ..
        } = commit
        else {
            unreachable!("a fresh HAMT build changes its placeholder");
        };
        roots.publish_rewritten(self.region.owner(), lease, &rewritten_existing_roots);
        self.policy.account_constructed_words(allocation_words);
        self.policy.settle_region_set_binary_usage(
            replacement_young_binary_words,
            replacement_old_binary_words,
        );
        drop(roots);
        Ok((retained, retirement_incident))
    }

    /// Lend one immutable RegionSet source through a bounded yielding
    /// semantic pair operation and its nonmoving descendant fulfillment.
    #[doc(hidden)]
    pub fn with_yielding_semantic_pair_loan<R>(
        &mut self,
        visit: impl for<'loan> FnOnce(&mut dreamvm_term::RegionSetSemanticPairLoan<'loan>) -> R,
    ) -> R {
        self.region.owner().with_yielding_semantic_pair_loan(visit)
    }

    /// Start or resume one operand-local semantic comparison.
    ///
    /// The caller re-resolves both holder coordinates for every invocation.
    /// A capacity request ends this lexical read before host-only workspace
    /// reservation and the next RunLease revalidates both owner receipts.
    #[doc(hidden)]
    pub fn start_or_resume_lexical_semantic_pair(
        &mut self,
        workspace: &mut dreamvm_term::PreparedLexicalSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        purpose: dreamvm_term::PreparedLexicalSemanticPurpose,
        left: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        right: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedLexicalSemanticWorkspaceProgress,
        dreamvm_term::PreparedLexicalSemanticWorkspaceFailure,
    > {
        self.region.owner().start_or_resume_lexical_semantic_pair(
            workspace,
            capability,
            purpose,
            left,
            right,
            work_budget,
        )
    }

    /// Start or resume one operand-local exact semantic hash.
    #[doc(hidden)]
    pub fn start_or_resume_lexical_semantic_hash(
        &mut self,
        workspace: &mut dreamvm_term::PreparedLexicalSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        operand: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedLexicalSemanticWorkspaceProgress,
        dreamvm_term::PreparedLexicalSemanticWorkspaceFailure,
    > {
        self.region.owner().start_or_resume_lexical_semantic_hash(
            workspace,
            capability,
            operand,
            work_budget,
        )
    }

    /// Retain the payload-owner-free semantic plan for one current map update.
    #[doc(hidden)]
    pub fn prepare_map_update_semantic_plan_receipt(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.region
            .owner()
            .prepare_map_update_semantic_plan_receipt(lease, source, update_generation, source_role)
    }

    /// Classify one current resident map source.
    #[doc(hidden)]
    pub fn map_update_source_kind(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateSourceKind,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.region.owner().map_update_source_kind(lease, source)
    }

    /// Prepare one source-free direct HAMT candidate route under this owner.
    #[doc(hidden)]
    pub fn prepare_direct_hamt_point_candidates(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
    ) -> Result<
        dreamvm_term::PreparedDirectHamtPointCandidates,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.region.owner().prepare_direct_hamt_point_candidates(
            lease,
            source,
            update_generation,
            source_role,
            hash,
        )
    }

    /// Revalidate a direct HAMT route and read one public candidate key.
    #[doc(hidden)]
    pub fn direct_hamt_point_candidate_key(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        receipt: &dreamvm_term::PreparedDirectHamtPointCandidates,
        candidate: usize,
    ) -> Result<ExecutionWord, dreamvm_term::PreparedMapUpdateSemanticPlanRejection> {
        self.region.owner().direct_hamt_point_candidate_key(
            lease,
            source,
            update_generation,
            source_role,
            receipt,
            candidate,
        )
    }

    /// Return one current resident Flat map's exact pair count.
    #[doc(hidden)]
    pub fn map_update_flat_pair_count(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
    ) -> Result<usize, dreamvm_term::PreparedMapUpdateSemanticPlanRejection> {
        self.region
            .owner()
            .map_update_flat_pair_count(lease, source)
    }

    /// Prepare a Flat point-order key root under the current owner.
    #[doc(hidden)]
    pub fn prepare_map_update_flat_key_root_need(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        source_role: usize,
        source: ExecutionWord,
        pair: usize,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.region.owner().prepare_map_update_flat_key_root_need(
            lease,
            update_generation,
            source_role,
            source,
            pair,
            workspace,
        )
    }

    /// Compare a scoped Flat insertion candidate or prepare its ordinary root.
    #[allow(
        clippy::too_many_arguments,
        reason = "the point-order loan keeps exact source/key roles, operation capability, and charged work"
    )]
    #[doc(hidden)]
    pub fn prepare_map_update_flat_key_order(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        source_role: usize,
        pair: usize,
        incoming_role: usize,
        roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    > {
        self.region.owner().prepare_map_update_flat_key_order(
            lease,
            update_generation,
            source_role,
            pair,
            incoming_role,
            roots,
            capability,
            workspace,
            work_budget,
        )
    }

    /// Count one exact overlay-first candidate route under this owner.
    #[doc(hidden)]
    pub fn map_update_candidate_count(
        &mut self,
        lease: &SchedulerTermLease,
        receipt: &dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
    ) -> Result<usize, dreamvm_term::PreparedMapUpdateSemanticPlanRejection> {
        self.region.owner().map_update_candidate_count(
            lease,
            receipt,
            source,
            update_generation,
            source_role,
            hash,
        )
    }

    /// Report exact overlay and immutable-base route counts.
    #[doc(hidden)]
    pub fn map_update_candidate_route_report(
        &mut self,
        lease: &SchedulerTermLease,
        receipt: &dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateRouteReport,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.region.owner().map_update_candidate_route_report(
            lease,
            receipt,
            source,
            update_generation,
            source_role,
            hash,
        )
    }

    /// Prepare one source-free current-overlay candidate-root need.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_map_update_resident_semantic_root_need(
        &mut self,
        lease: &SchedulerTermLease,
        receipt: &dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
        candidate: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.region
            .owner()
            .prepare_map_update_resident_semantic_root_need(
                lease,
                receipt,
                source,
                update_generation,
                source_role,
                hash,
                candidate,
            )
    }

    /// Resume one bounded selected map-update collision comparison.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn start_or_resume_map_update_candidate_equality(
        &mut self,
        lease: &SchedulerTermLease,
        receipt: &dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
        candidate: usize,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        resident_roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        incoming: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        incoming_role: Option<usize>,
        resident_candidate: Option<ExecutionWord>,
        resident_candidate_role: Option<usize>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    > {
        self.region
            .owner()
            .start_or_resume_map_update_candidate_equality(
                lease,
                receipt,
                source,
                update_generation,
                source_role,
                hash,
                candidate,
                workspace,
                Some(resident_roots),
                capability,
                incoming,
                incoming_role,
                resident_candidate,
                resident_candidate_role,
                work_budget,
            )
    }

    /// Resume one bounded rooted map-update operand hash.
    #[allow(
        clippy::too_many_arguments,
        reason = "the coordinator keeps owner, root geometry, workspace, and work budget explicit"
    )]
    #[doc(hidden)]
    pub fn start_or_resume_map_update_rooted_hash(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        root_role: usize,
        roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    > {
        self.region.owner().start_or_resume_map_update_rooted_hash(
            lease,
            update_generation,
            root_role,
            roots,
            workspace,
            capability,
            work_budget,
        )
    }

    /// Start one portable-hash cursor over an exact process-resident root.
    #[doc(hidden)]
    pub fn start_portable_hash_session(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        algorithm: dreamvm_term::RegionSetPortableHashAlgorithm,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashSession,
        dreamvm_term::RegionSetPortableHashRejection,
    > {
        self.region
            .owner()
            .start_portable_hash_session(lease, source, algorithm)
    }

    /// Refresh one inventoried portable-hash cursor after collection.
    #[doc(hidden)]
    pub fn refresh_portable_hash_session_after_collection(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_term::RegionSetPortableHashSession,
    ) -> Result<usize, dreamvm_term::RegionSetPortableHashRejection> {
        self.region
            .owner()
            .refresh_portable_hash_session_after_collection(lease, session)
    }

    /// Fill and bind the session's exact pending resident child without moving storage.
    ///
    /// # Errors
    /// Returns the original lower rejection; refused projection leaves the pending need.
    #[doc(hidden)]
    pub fn fulfill_portable_hash_resident_semantic_root(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_term::RegionSetPortableHashSession,
        frame: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), dreamvm_term::RegionSetPortableHashRejection> {
        self.region
            .owner()
            .fulfill_portable_hash_resident_semantic_root(lease, session, frame, need)
    }

    /// Advance one bounded portable-hash cursor slice.
    #[doc(hidden)]
    pub fn advance_portable_hash_session(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_term::RegionSetPortableHashSession,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashProgress,
        dreamvm_term::RegionSetPortableHashRejection,
    > {
        self.region
            .owner()
            .advance_portable_hash_session(lease, session, work_budget)
    }

    /// Resume one bounded pair over exact map-update operand loci.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn start_or_resume_map_update_semantic_pair(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        purpose: dreamvm_term::PreparedLexicalSemanticPurpose,
        left: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        left_resident_role: Option<usize>,
        left_activated_ordinal: Option<usize>,
        right: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        right_resident_role: Option<usize>,
        right_activated_ordinal: Option<usize>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    > {
        self.region
            .owner()
            .start_or_resume_map_update_semantic_pair(
                lease,
                update_generation,
                workspace,
                roots,
                capability,
                purpose,
                left,
                left_resident_role,
                left_activated_ordinal,
                right,
                right_resident_role,
                right_activated_ordinal,
                work_budget,
            )
    }

    /// Resume one yielding semantic pair with paired descendant-root admission.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn start_or_resume_yielding_map_update_semantic_pair(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        purpose: dreamvm_term::PreparedLexicalSemanticPurpose,
        left: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        left_resident_role: Option<usize>,
        left_activated_ordinal: Option<usize>,
        right: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        right_resident_role: Option<usize>,
        right_activated_ordinal: Option<usize>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    > {
        self.region
            .owner()
            .start_or_resume_yielding_map_update_semantic_pair(
                lease,
                update_generation,
                workspace,
                roots,
                capability,
                purpose,
                left,
                left_resident_role,
                left_activated_ordinal,
                right,
                right_resident_role,
                right_activated_ordinal,
                work_budget,
            )
    }

    /// Advance one bounded process-resident map snapshot schedule.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn start_or_resume_resident_map_snapshot(
        &mut self,
        lease: &SchedulerTermLease,
        snapshot_generation: u64,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        source_role: usize,
        position: usize,
        direction: dreamvm_term::RegionSetPersistentMapSnapshotDirection,
        role: dreamvm_term::RegionSetPersistentMapSnapshotRole,
        order: dreamvm_term::PreparedResidentMapSnapshotOrder,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedResidentMapSnapshotProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    > {
        self.region.owner().start_or_resume_resident_map_snapshot(
            lease,
            snapshot_generation,
            workspace,
            roots,
            capability,
            source_role,
            position,
            direction,
            role,
            order,
            work_budget,
        )
    }

    /// Reproject one completed rooted GetMapElements selection.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn finish_map_update_get_map_elements_selection(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        map: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        map_resident_role: Option<usize>,
        map_activated_ordinal: Option<usize>,
    ) -> Result<
        dreamvm_term::PreparedGetMapElementsSelectionBatch,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    > {
        self.region
            .owner()
            .finish_map_update_get_map_elements_selection(
                lease,
                update_generation,
                workspace,
                roots,
                capability,
                map,
                map_resident_role,
                map_activated_ordinal,
            )
    }

    /// Resume one bounded activated map-update operand hash.
    #[allow(
        clippy::too_many_arguments,
        reason = "the coordinator keeps activation, operand, workspace, and work budget explicit"
    )]
    #[doc(hidden)]
    pub fn start_or_resume_map_update_activated_hash(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        activated_ordinal: usize,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        operand: &dreamvm_term::ActivatedModuleLiteralTermRef<'_>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    > {
        self.region
            .owner()
            .start_or_resume_map_update_activated_hash(
                lease,
                update_generation,
                activated_ordinal,
                workspace,
                capability,
                operand,
                work_budget,
            )
    }

    /// Resolve one logical resident map child into an inventoried placeholder.
    ///
    /// The scheduler supplies the complete running rootset plus exact global
    /// source and target ordinals. The source word is copied only inside this
    /// stopped owner scope, and the term crate can publish the resolved child
    /// only into the staged target slot. Neither word escapes this call.
    #[doc(hidden)]
    pub fn fulfill_map_update_resident_semantic_root<'roots, Retained, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        source_role: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, Retained, usize, usize),
            InventoryError,
        >,
    ) -> Result<Retained, ProcessRegionMapUpdateSemanticRootFailure<InventoryError>> {
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionMapUpdateSemanticRootFailure::TermDomain)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let (mut roots, retained, source_ordinal, target_ordinal) =
            build(&mut admission).map_err(ProcessRegionMapUpdateSemanticRootFailure::Inventory)?;
        drop(admission);
        if source_ordinal == target_ordinal {
            return Err(ProcessRegionMapUpdateSemanticRootFailure::RootOrdinal);
        }
        let source = roots
            .copied_word(source_ordinal)
            .ok_or(ProcessRegionMapUpdateSemanticRootFailure::RootOrdinal)?;
        let target = roots
            .slot_mut(target_ordinal)
            .ok_or(ProcessRegionMapUpdateSemanticRootFailure::RootOrdinal)?;
        self.region
            .owner()
            .fulfill_map_update_resident_semantic_root(
                lease,
                source,
                update_generation,
                source_role,
                need,
                target,
            )
            .map_err(ProcessRegionMapUpdateSemanticRootFailure::Resolve)?;
        drop(roots);
        Ok(retained)
    }

    /// Fill one exact holder slot through the existing nonmoving projection.
    ///
    /// The caller lends its purpose-qualified source and nil destination under
    /// one stopped turn; the lower owner requalifies the source and logical need.
    ///
    /// # Errors
    /// Domain, role, route or source refusal leaves the destination unchanged.
    #[doc(hidden)]
    pub fn fulfill_nonmoving_map_update_resident_semantic_root(
        &self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
        target: &mut ExecutionWord,
    ) -> Result<(), ProcessRegionMapUpdateSemanticRootFailure<core::convert::Infallible>> {
        self.region
            .owner()
            .fulfill_map_update_resident_semantic_root(
                lease,
                source,
                update_generation,
                source_role,
                need,
                target,
            )
            .map_err(ProcessRegionMapUpdateSemanticRootFailure::Resolve)
    }

    /// Project one lexical child into an exact holder-owned nil tail.
    /// The stopped lease and current module capability qualify the source;
    /// existing storage, publication and semantic roles remain unchanged.
    ///
    /// # Errors
    /// Domain, capability, role or source refusal leaves the tail unchanged.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "fulfillment qualifies each exact source and pending role"
    )]
    pub fn fulfill_nonmoving_lexical_map_update_resident_semantic_root(
        &self,
        lease: &SchedulerTermLease,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
        target: &mut ExecutionWord,
    ) -> Result<(), ProcessRegionMapUpdateSemanticRootFailure<core::convert::Infallible>> {
        self.region
            .owner()
            .fulfill_lexical_map_update_resident_semantic_root(
                lease,
                capability,
                source,
                update_generation,
                source_role,
                need,
                target,
            )
            .map_err(ProcessRegionMapUpdateSemanticRootFailure::Resolve)
    }

    /// Resolve one lexical resident-map child through the complete stopped
    /// root inventory and exact current activated-module authority.
    #[doc(hidden)]
    pub fn fulfill_lexical_map_update_resident_semantic_root<'roots, Retained, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        update_generation: u64,
        source_role: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, Retained, usize, usize),
            InventoryError,
        >,
    ) -> Result<Retained, ProcessRegionMapUpdateSemanticRootFailure<InventoryError>> {
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionMapUpdateSemanticRootFailure::TermDomain)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let (mut roots, retained, source_ordinal, target_ordinal) =
            build(&mut admission).map_err(ProcessRegionMapUpdateSemanticRootFailure::Inventory)?;
        drop(admission);
        if source_ordinal == target_ordinal {
            return Err(ProcessRegionMapUpdateSemanticRootFailure::RootOrdinal);
        }
        let source = roots
            .copied_word(source_ordinal)
            .ok_or(ProcessRegionMapUpdateSemanticRootFailure::RootOrdinal)?;
        let target = roots
            .slot_mut(target_ordinal)
            .ok_or(ProcessRegionMapUpdateSemanticRootFailure::RootOrdinal)?;
        self.region
            .owner()
            .fulfill_lexical_map_update_resident_semantic_root(
                lease,
                capability,
                source,
                update_generation,
                source_role,
                need,
                target,
            )
            .map_err(ProcessRegionMapUpdateSemanticRootFailure::Resolve)?;
        drop(roots);
        Ok(retained)
    }

    /// Try a map point using only its exact stopped local source roles.
    ///
    /// # Errors
    /// Refusal leaves every supplied slot unchanged and retains promotion data.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments, clippy::result_large_err)]
    pub fn try_install_nonmoving_map_update_point(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        current_map: &mut ExecutionWord,
        key: ExecutionWord,
        value: ExecutionWord,
        hash: u64,
        route: dreamvm_term::PreparedMapUpdatePointRoute,
        promotion: Option<dreamvm_term::PreparedMapUpdateFlatPromotion>,
    ) -> Result<
        ProcessRegionMapUpdatePointAttempt,
        ProcessRegionMapUpdatePointFailure<core::convert::Infallible>,
    > {
        let map = *current_map;
        self.try_install_nonmoving_map_point(
            lease,
            update_generation,
            current_map,
            &[map, key, value],
            promotion,
            |region_set| {
                region_set.prepare_map_update_point_receipt(
                    lease,
                    update_generation,
                    0,
                    map,
                    1,
                    key,
                    2,
                    value,
                    hash,
                    route,
                )
            },
        )
    }

    /// Attempt a qualified removal with only its exact map and key roles.
    ///
    /// # Errors
    /// Refusal preserves the holder; a miss retains the same receipt.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments, clippy::result_large_err)]
    pub fn try_install_nonmoving_map_remove_point(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        current_map: &mut ExecutionWord,
        key: ExecutionWord,
        hash: u64,
        route: dreamvm_term::PreparedMapUpdatePointRoute,
    ) -> Result<
        ProcessRegionMapUpdatePointAttempt,
        ProcessRegionMapUpdatePointFailure<core::convert::Infallible>,
    > {
        let map = *current_map;
        self.try_install_nonmoving_map_point(
            lease,
            update_generation,
            current_map,
            &[map, key],
            None,
            |region_set| {
                region_set.prepare_map_remove_point_receipt(
                    lease,
                    update_generation,
                    0,
                    map,
                    1,
                    key,
                    hash,
                    route,
                )
            },
        )
    }

    /// The shared transaction of the update and remove point installs. Role 0 of
    /// `roots` is the current map, which the commit rewrites in place.
    #[allow(clippy::result_large_err)]
    fn try_install_nonmoving_map_point(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        current_map: &mut ExecutionWord,
        roots: &[ExecutionWord],
        promotion: Option<dreamvm_term::PreparedMapUpdateFlatPromotion>,
        prepare_receipt: impl FnOnce(
            &RegionSetOwner,
        ) -> Result<
            dreamvm_term::PreparedMapUpdatePointReceipt,
            dreamvm_term::RegionSetMapUpdatePointRejection,
        >,
    ) -> Result<
        ProcessRegionMapUpdatePointAttempt,
        ProcessRegionMapUpdatePointFailure<core::convert::Infallible>,
    > {
        let identity = match self.region.owner().root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(rejection) => {
                return Err(ProcessRegionMapUpdatePointFailure::TermDomain {
                    rejection,
                    promotion,
                });
            }
        };
        if self.is_encode_fenced() {
            return Err(ProcessRegionMapUpdatePointFailure::Prepare {
                rejection: dreamvm_term::RegionSetMapUpdatePointRejection::EncodeFenced,
                promotion,
            });
        }
        let mut local_roots = Vec::new();
        if local_roots.try_reserve_exact(roots.len()).is_err()
            || local_roots.capacity() != roots.len()
        {
            return Err(
                ProcessRegionMapUpdatePointFailure::RootScratchAllocationFailure { promotion },
            );
        }
        local_roots.extend_from_slice(roots);
        let receipt = match prepare_receipt(self.region.owner()) {
            Ok(receipt) => receipt,
            Err(rejection) => {
                return Err(ProcessRegionMapUpdatePointFailure::Prepare {
                    rejection,
                    promotion,
                });
            }
        };
        let baseline = self.policy.region_set_binary_vheap_base();
        let commit = match self
            .region
            .owner_mut()
            .try_install_prepared_nonmoving_map_update_point(
                lease,
                update_generation,
                local_roots.into_boxed_slice(),
                receipt,
                promotion,
                baseline,
            )
            .map_err(ProcessRegionMapUpdatePointFailure::Install)?
        {
            Ok(commit) => commit,
            Err((local_roots, receipt)) => {
                return Ok(ProcessRegionMapUpdatePointAttempt::NeedsInventory(
                    PreparedProcessRegionMapUpdatePoint {
                        identity,
                        local_roots,
                        receipt,
                        update_generation,
                    },
                ));
            }
        };
        let (rewritten, changed, totals, retirement_incident, allocation_words) = match commit {
            dreamvm_term::RegionSetMapUpdatePointCommit::NoOp {
                rewritten_existing_roots,
                ..
            } => (rewritten_existing_roots, false, None, false, 0),
            dreamvm_term::RegionSetMapUpdatePointCommit::Changed {
                rewritten_existing_roots,
                replacement_young_binary_words,
                replacement_old_binary_words,
                retirement_incident,
                allocation_words,
                ..
            } => (
                rewritten_existing_roots,
                true,
                Some((replacement_young_binary_words, replacement_old_binary_words)),
                retirement_incident,
                allocation_words,
            ),
        };
        assert_eq!(
            rewritten.len(),
            roots.len(),
            "a nonmoving point preserves its exact local role cohort"
        );
        *current_map = rewritten[0];
        self.policy.account_constructed_words(allocation_words);
        if let Some((young, old)) = totals {
            self.policy.settle_region_set_binary_usage(young, old);
        }
        Ok(ProcessRegionMapUpdatePointAttempt::Committed(
            ProcessRegionMapUpdatePointCommit {
                changed,
                retirement_incident,
            },
        ))
    }

    /// Admit complete roots for the original same-publication point miss.
    ///
    /// # Errors
    /// Refusal preserves promotion ownership and leaves the holder unchanged.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn install_prepared_map_update_point<'roots, Retained, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        mut pending: PreparedProcessRegionMapUpdatePoint,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, Retained, usize, usize, usize),
            InventoryError,
        >,
    ) -> Result<
        (Retained, ProcessRegionMapUpdatePointCommit),
        ProcessRegionMapUpdatePointFailure<InventoryError>,
    > {
        let promotion = pending.receipt.take_flat_promotion();
        let identity = match self.region.owner().root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(rejection) => {
                return Err(ProcessRegionMapUpdatePointFailure::TermDomain {
                    rejection,
                    promotion,
                });
            }
        };
        if self.is_encode_fenced() {
            return Err(ProcessRegionMapUpdatePointFailure::Prepare {
                rejection: dreamvm_term::RegionSetMapUpdatePointRejection::EncodeFenced,
                promotion,
            });
        }
        if !identity.same_publication(&pending.identity) {
            return Err(ProcessRegionMapUpdatePointFailure::Prepare {
                rejection: dreamvm_term::RegionSetMapUpdatePointRejection::SourceChanged,
                promotion,
            });
        }
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let (mut roots, retained, current_map_ordinal, key_ordinal, value_ordinal) =
            match build(&mut admission) {
                Ok(parts) => parts,
                Err(rejection) => {
                    return Err(ProcessRegionMapUpdatePointFailure::Inventory {
                        rejection,
                        promotion,
                    });
                }
            };
        drop(admission);
        if current_map_ordinal == key_ordinal || current_map_ordinal == value_ordinal {
            return Err(ProcessRegionMapUpdatePointFailure::CommitInvariant { promotion });
        }
        let mut root_words = Vec::new();
        if root_words.try_reserve_exact(roots.len()).is_err() {
            return Err(
                ProcessRegionMapUpdatePointFailure::RootScratchAllocationFailure { promotion },
            );
        }
        root_words.extend(roots.iter().copied());
        if root_words.capacity() != roots.len() {
            return Err(
                ProcessRegionMapUpdatePointFailure::RootScratchAllocationFailure { promotion },
            );
        }
        if [current_map_ordinal, key_ordinal, value_ordinal]
            .into_iter()
            .any(|ordinal| ordinal >= root_words.len())
        {
            return Err(ProcessRegionMapUpdatePointFailure::CommitInvariant { promotion });
        }
        if let Err(rejection) = pending.receipt.rebind_root_roles(
            &pending.local_roots,
            &root_words,
            [current_map_ordinal, key_ordinal, value_ordinal],
        ) {
            return Err(ProcessRegionMapUpdatePointFailure::Prepare {
                rejection,
                promotion,
            });
        }
        drop(pending.local_roots);
        let receipt = pending.receipt;
        let update_generation = pending.update_generation;
        let binary_baseline = self.policy.region_set_binary_vheap_base();
        let commit = self
            .region
            .owner_mut()
            .install_prepared_map_update_point_with_binary_baseline(
                lease,
                update_generation,
                root_words.into_boxed_slice(),
                receipt,
                promotion,
                binary_baseline,
            )
            .map_err(ProcessRegionMapUpdatePointFailure::Install)?;
        let (rewritten_existing_roots, changed, totals, retirement_incident, allocation_words) =
            match commit {
                dreamvm_term::RegionSetMapUpdatePointCommit::NoOp {
                    rewritten_existing_roots,
                    ..
                } => (rewritten_existing_roots, false, None, false, 0),
                dreamvm_term::RegionSetMapUpdatePointCommit::Changed {
                    rewritten_existing_roots,
                    replacement_young_binary_words,
                    replacement_old_binary_words,
                    retirement_incident,
                    allocation_words,
                    ..
                } => (
                    rewritten_existing_roots,
                    true,
                    Some((replacement_young_binary_words, replacement_old_binary_words)),
                    retirement_incident,
                    allocation_words,
                ),
            };
        roots.publish_rewritten(self.region.owner(), lease, &rewritten_existing_roots);
        self.policy.account_constructed_words(allocation_words);
        if let Some((young, old)) = totals {
            self.policy.settle_region_set_binary_usage(young, old);
        }
        drop(roots);
        Ok((
            retained,
            ProcessRegionMapUpdatePointCommit {
                changed,
                retirement_incident,
            },
        ))
    }

    /// Complete one GetMapElements selection without retaining a pin across
    /// its yielding semantic slices.
    #[doc(hidden)]
    pub fn finish_get_map_elements_selection(
        &mut self,
        workspace: &mut dreamvm_term::PreparedLexicalSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        map: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
    ) -> Result<
        dreamvm_term::PreparedGetMapElementsSelectionBatch,
        dreamvm_term::PreparedLexicalSemanticWorkspaceRejection,
    > {
        self.region
            .owner()
            .finish_get_map_elements_selection(workspace, capability, map)
    }

    /// Execute one bounded persistent-map snapshot step against the complete
    /// process root inventory.
    ///
    /// The RegionSet replacement and role-specific result cons commit together.
    /// Only the two physical binary usage totals are projected into the term
    /// transaction. After its swap, the complete private binary-vheap policy is
    /// settled from the commit report without allocation. The returned value is
    /// opaque and must publish into a reserved holder.
    ///
    /// # Errors
    ///
    /// Returns a typed pair, atom-resolution, inventory, or RegionSet
    /// transaction failure before any rejected state is published.
    ///
    /// # Panics
    ///
    /// Panics if a successful lower install omits its validated accumulator root.
    #[allow(
        clippy::too_many_arguments,
        reason = "the destination operation keeps the exact inventory, pair roles, and atom authority explicit"
    )]
    pub fn install_persistent_map_snapshot_step<'roots, InventoryError, ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        map_root_ordinal: usize,
        accumulator_root_ordinal: usize,
        checkpoint: RegionSetPersistentMapSnapshotCheckpoint,
        direction: RegionSetPersistentMapSnapshotDirection,
        role: RegionSetPersistentMapSnapshotRole,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionPersistentMapSnapshotStep,
        ProcessRegionPersistentMapPairFailure<InventoryError, ResolveError>,
    > {
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionPersistentMapPairFailure::TermDomain)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let mut roots =
            build(&mut admission).map_err(ProcessRegionPersistentMapPairFailure::Inventory)?;
        drop(admission);
        let root_words = exact_root_scratch(roots.len(), roots.iter())
            .ok_or(ProcessRegionPersistentMapPairFailure::RootScratchAllocationFailure)?;

        let base = self.policy.region_set_binary_vheap_base();
        let step = self
            .region
            .owner_mut()
            .install_persistent_map_snapshot_step(
                lease,
                root_words.into_boxed_slice(),
                map_root_ordinal,
                accumulator_root_ordinal,
                checkpoint,
                direction,
                role,
                resolve_atom,
                base,
            )
            .map_err(ProcessRegionPersistentMapPairFailure::Install)?;
        let RegionSetPersistentMapSnapshotStep::Advanced {
            commit,
            next_checkpoint,
            has_more,
        } = step
        else {
            let RegionSetPersistentMapSnapshotStep::End = step else {
                unreachable!("persistent snapshot step variants are exhaustive")
            };
            return Ok(ProcessRegionPersistentMapSnapshotStep::End);
        };
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            roots.publish_rewritten(self.region.owner(), lease, rewritten);
        }
        self.policy
            .account_constructed_words(commit.allocation_words);
        self.policy.settle_region_set_binary_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        *roots
            .slot_mut(accumulator_root_ordinal)
            .expect("a successful snapshot install validated its accumulator root") =
            commit.exported_root;
        Ok(ProcessRegionPersistentMapSnapshotStep::Advanced {
            next_checkpoint,
            has_more,
            retirement_incident: commit.retirement_incident,
        })
    }

    /// Append a scalar snapshot prefix before complete inventory admission.
    /// A capacity miss retains the original batch; a compound front selects
    /// the unchanged ordinary field terminal without complete admission.
    ///
    /// # Errors
    /// Rejects stale pins, source qualification, allocation, or build failure.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn try_scalar_snapshot_batch_tail(
        &mut self,
        lease: &SchedulerTermLease,
        pins: Vec<RegionSetPinnedTerm>,
        batch: dreamvm_term::PreparedResidentScalarSnapshotBatch,
    ) -> Result<
        Result<
            Option<ProcessRegionScalarSnapshotBatchCommit>,
            dreamvm_term::PreparedResidentScalarSnapshotBatch,
        >,
        ProcessRegionResidentMapSnapshotFailure<core::convert::Infallible>,
    > {
        use ProcessRegionResidentMapSnapshotFailure as Failure;
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(Failure::TermDomain)?;
        let roots = self
            .region
            .owner()
            .combine_complete_roots_and_pins(&identity, 0, core::iter::empty(), pins)
            .map_err(|_| Failure::RootScratchAllocationFailure)?;
        if roots.len() != 2 {
            return Err(Failure::Build(
                RegionSetTermBuildRejection::InvalidBuiltTerm,
            ));
        }
        let base = self.policy.region_set_binary_vheap_base();
        let committed = match self
            .region
            .owner_mut()
            .try_install_scalar_snapshot_batch_tail(lease, roots, batch, base)
            .map_err(Failure::Build)?
        {
            Ok(Some(committed)) => committed,
            Ok(None) => return Ok(Ok(None)),
            Err(batch) => return Ok(Err(batch)),
        };
        let commit = committed.commit;
        debug_assert!(commit.rewritten_existing_roots.is_none());
        self.policy
            .account_constructed_words(commit.allocation_words);
        self.policy.settle_region_set_binary_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        Ok(Ok(Some((
            ProcessBuiltTerm {
                fragment_words: 0,
                fragment_span: None,
                cohort_outputs: None,
                literal_area_admissions: None,
                word: commit.exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            committed.associations,
            committed.has_more,
            committed.batch,
        ))))
    }

    /// Commit a bounded immediate snapshot prefix under one complete root
    /// admission. `None` leaves the owner and snapshot cursor unchanged so the
    /// ordinary per-entry terminal can handle the first compound field.
    ///
    /// # Errors
    ///
    /// Returns an inventory, root admission, allocation, or snapshot-install rejection.
    #[allow(clippy::too_many_arguments)]
    pub fn install_scalar_snapshot_batch<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        map_root_ordinal: usize,
        accumulator_root_ordinal: usize,
        batch: dreamvm_term::PreparedResidentScalarSnapshotBatch,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, ProcessRegionPostCollection<'roots>),
            InventoryError,
        >,
    ) -> Result<
        Option<ProcessRegionScalarSnapshotBatchCommit>,
        ProcessRegionResidentMapSnapshotFailure<InventoryError>,
    > {
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionResidentMapSnapshotFailure::TermDomain)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let (mut roots, post_rewrite) =
            build(&mut admission).map_err(ProcessRegionResidentMapSnapshotFailure::Inventory)?;
        drop(admission);
        let root_words = exact_root_scratch(roots.len(), roots.iter())
            .ok_or(ProcessRegionResidentMapSnapshotFailure::RootScratchAllocationFailure)?;
        let base = self.policy.region_set_binary_vheap_base();
        let Some(committed) = self
            .region
            .owner_mut()
            .install_scalar_snapshot_batch(
                lease,
                root_words.into_boxed_slice(),
                map_root_ordinal,
                accumulator_root_ordinal,
                batch,
                base,
            )
            .map_err(ProcessRegionResidentMapSnapshotFailure::Build)?
        else {
            return Ok(None);
        };
        let commit = committed.commit;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            roots.publish_rewritten(self.region.owner(), lease, rewritten);
            post_rewrite.run(self.region.owner(), lease, Some(capability), rewritten);
        }
        self.policy
            .account_constructed_words(commit.allocation_words);
        self.policy.settle_region_set_binary_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        Ok(Some((
            ProcessBuiltTerm {
                fragment_words: 0,
                fragment_span: None,
                cohort_outputs: None,
                literal_area_admissions: None,
                word: commit.exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            committed.associations,
            committed.has_more,
            committed.batch,
        )))
    }

    /// Publish qualified resident map values without collecting or moving storage.
    ///
    /// # Errors
    ///
    /// Retains the selection on activation, publication, pin, or allocation refusal.
    #[allow(
        clippy::type_complexity,
        reason = "nested results distinguish ready output, unchanged fallback batch, and refusal retaining the original batch"
    )]
    pub fn try_install_resident_get_map_elements_selection(
        &self,
        lease: &SchedulerTermLease,
        selection: PreparedGetMapElementsSelectionBatch,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
    ) -> Result<
        Result<ProcessBuiltTermCohort, PreparedGetMapElementsSelectionBatch>,
        (
            PreparedGetMapElementsSelectionBatch,
            RegionSetPersistentMapPairFailure<core::convert::Infallible>,
        ),
    > {
        if !selection.matches_activated_qualification(capability) {
            return Err((
                selection,
                RegionSetPersistentMapPairFailure {
                    rejection: dreamvm_term::RegionSetPersistentMapPairRejection::InvalidSource,
                    retirement_incident: false,
                },
            ));
        }
        self.region
            .owner()
            .try_install_resident_get_map_elements_selection(lease, selection)
            .map(|result| {
                result.map(|words| ProcessBuiltTermCohort {
                    words,
                    literal_area_admissions: None,
                    _thread_bound: core::marker::PhantomData,
                })
            })
    }

    /// Install the current GetMapElements value as one opaque cohort.
    ///
    /// The lexical selection, complete holder inventory, transient resident
    /// pins, persistent imports, and the current output enter one stopped
    /// RegionSet replacement. Only the complete inventory prefix is published
    /// back to process holders. The transient suffix is retired inside this
    /// call and the result remains opaque until the opcode commits its current
    /// destination.
    ///
    /// # Errors
    ///
    /// Returns an activation, inventory, atom-resolution, or install rejection.
    #[allow(
        clippy::too_many_arguments,
        reason = "the opcode transaction keeps activation, inventory, atom resolution, and selected values explicit"
    )]
    pub fn install_get_map_elements_selection<'roots, InventoryError, ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        selection: PreparedGetMapElementsSelectionBatch,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessBuiltTermCohort,
        ProcessRegionPersistentMapPairFailure<InventoryError, ResolveError>,
    > {
        if !selection.matches_activated_qualification(capability) {
            return Err(ProcessRegionPersistentMapPairFailure::Install(
                RegionSetPersistentMapPairFailure {
                    rejection: dreamvm_term::RegionSetPersistentMapPairRejection::InvalidSource,
                    retirement_incident: false,
                },
            ));
        }
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionPersistentMapPairFailure::TermDomain)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let mut roots =
            build(&mut admission).map_err(ProcessRegionPersistentMapPairFailure::Inventory)?;
        drop(admission);
        let complete_root_count = roots.len();

        let base = self.policy.region_set_binary_vheap_base();
        let commit = self
            .region
            .owner_mut()
            .install_get_map_elements_selection(
                lease,
                complete_root_count,
                roots.iter().copied(),
                selection,
                resolve_atom,
                base,
            )
            .map_err(ProcessRegionPersistentMapPairFailure::Install)?;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            debug_assert!(rewritten.len() >= complete_root_count);
            roots.publish_rewritten(self.region.owner(), lease, rewritten);
        }
        self.policy.settle_region_set_install_report(&commit.report);
        Ok(ProcessBuiltTermCohort {
            words: commit.exported_roots,
            literal_area_admissions: None,
            _thread_bound: core::marker::PhantomData,
        })
    }
}

/// Failure before one persistent-map pair result becomes publishable.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionPersistentMapPairFailure<InventoryError, ResolveError> {
    /// The scheduler lease cannot operate on this process term domain.
    TermDomain(TermDomainClockRejection),
    /// The complete holder inventory could not be produced.
    Inventory(InventoryError),
    /// Exact root scratch could not be reserved before mutation.
    RootScratchAllocationFailure,
    /// The purpose-bound RegionSet transaction rejected before publication.
    Install(RegionSetPersistentMapPairFailure<ResolveError>),
}

/// Built accumulator, committed association count, continuation flag and cursor.
/// Both the fitting and moving snapshot terminals return this same publication.
#[doc(hidden)]
pub type ProcessRegionScalarSnapshotBatchCommit = (
    ProcessBuiltTerm,
    usize,
    bool,
    dreamvm_term::PreparedResidentScalarSnapshotBatch,
);

/// Failure before a resident map snapshot cons becomes publishable.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionResidentMapSnapshotFailure<InventoryError> {
    TermDomain(TermDomainClockRejection),
    Inventory(InventoryError),
    RootScratchAllocationFailure,
    Build(RegionSetTermBuildRejection),
}

/// Failure before one dynamic map-semantic root joins its holder inventory.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionMapUpdateSemanticRootFailure<InventoryError> {
    /// The scheduler lease cannot operate on this process term domain.
    TermDomain(TermDomainClockRejection),
    /// The complete holder inventory could not be produced.
    Inventory(InventoryError),
    /// Source or placeholder ordinal lies outside the exact rootset.
    RootOrdinal,
    /// Current source, route, plan, or origin qualification changed.
    Resolve(dreamvm_term::PreparedMapUpdateSemanticPlanRejection),
}

/// Failure before one logical map-update point joins the complete inventory.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionMapUpdatePointFailure<InventoryError> {
    /// The scheduler lease cannot operate on this process term domain.
    TermDomain {
        rejection: TermDomainClockRejection,
        promotion: Option<dreamvm_term::PreparedMapUpdateFlatPromotion>,
    },
    /// The complete holder inventory could not be produced.
    Inventory {
        rejection: InventoryError,
        promotion: Option<dreamvm_term::PreparedMapUpdateFlatPromotion>,
    },
    /// Exact complete-root scratch could not be reserved before mutation.
    RootScratchAllocationFailure {
        promotion: Option<dreamvm_term::PreparedMapUpdateFlatPromotion>,
    },
    /// Current roots no longer qualify the source-free logical point.
    Prepare {
        rejection: dreamvm_term::RegionSetMapUpdatePointRejection,
        promotion: Option<dreamvm_term::PreparedMapUpdateFlatPromotion>,
    },
    /// The stopped RegionSet transaction rejected before publication.
    Install(dreamvm_term::RegionSetMapUpdatePointFailure),
    /// A private point commit returned an impossible result shape.
    CommitInvariant {
        promotion: Option<dreamvm_term::PreparedMapUpdateFlatPromotion>,
    },
}

/// Same-publication source-free receipt for a local point miss.
#[doc(hidden)]
#[must_use = "the original point must install or return its promotion"]
pub struct PreparedProcessRegionMapUpdatePoint {
    identity: RegionRootScanIdentity,
    local_roots: Box<[ExecutionWord]>,
    receipt: dreamvm_term::PreparedMapUpdatePointReceipt,
    update_generation: u64,
}

impl PreparedProcessRegionMapUpdatePoint {
    /// Observe whether this receipt still names the original heap publication.
    ///
    /// A false observation grants no access. The caller must recover the
    /// original promotion and prepare again against its current rooted slots.
    #[doc(hidden)]
    #[must_use]
    pub fn matches_publication(
        &self,
        scope: &ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> bool {
        scope
            .region
            .owner()
            .root_scan_identity(lease)
            .is_ok_and(|identity| identity.same_publication(&self.identity))
    }

    /// Count the original local roots retained by this unpublished point.
    #[doc(hidden)]
    #[must_use]
    pub fn root_count(&self) -> usize {
        self.local_roots.len()
    }

    /// Visit the original point roots as part of its owning holder inventory.
    ///
    /// The publication receipt remains unchanged. Collection can rewrite these
    /// slots, but installing the receipt still requires fresh publication
    /// qualification; a stale receipt must return its original promotion.
    #[doc(hidden)]
    pub fn visit_roots_mut<'roots>(
        &'roots mut self,
        mut visit: impl FnMut(&'roots mut ExecutionWord),
    ) {
        for root in &mut self.local_roots {
            visit(root);
        }
    }

    /// Recover the move-only promotion if complete inventory cannot open.
    pub fn take_flat_promotion(&mut self) -> Option<dreamvm_term::PreparedMapUpdateFlatPromotion> {
        self.receipt.take_flat_promotion()
    }
}

/// Opaque result and scalar progress from one persistent-map snapshot step.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionPersistentMapSnapshotStep {
    End,
    Advanced {
        next_checkpoint: RegionSetPersistentMapSnapshotCheckpoint,
        has_more: bool,
        retirement_incident: bool,
    },
}
