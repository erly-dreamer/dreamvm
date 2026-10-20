//! Fragment root batches, heap-copy transit and fragment copy preparation.

#![forbid(unsafe_code)]

use super::*;

impl RegionSetOwner {
    /// Start detaching one complete same-owner root cohort into a VM-local Fragment.
    ///
    /// The session retains the caller's original root vector. Lease and root
    /// qualification precede traversal or session publication. This read-only
    /// source operation leaves the resident values and source owner unchanged;
    /// rejection drops only the supplied coordinate storage.
    ///
    /// # Errors
    ///
    /// Returns the first term-domain, root, storage, allocation, structural,
    /// or Fragment lifecycle rejection before a detach session is published.
    #[doc(hidden)]
    pub fn start_fragment_root_batch_detach(
        &self,
        lease: &SchedulerTermLease,
        roots: Vec<ExecutionWord>,
    ) -> Result<RegionSetFragmentDetachSession, RegionSetFragmentDetachRejection> {
        if roots.is_empty() {
            return Err(RegionSetFragmentDetachRejection::ZeroRoots);
        }
        lease
            .validate_region_set_detach_open()
            .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
        for (index, root) in roots.iter().copied().enumerate() {
            self.shallow_validate_root_word(&identity, root)
                .map_err(|rejection| RegionSetFragmentDetachRejection::Root { index, rejection })?;
        }
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        let traversal = trace_region_set_detach_cohort(
            &source,
            &roots,
            RegionSetFragmentDetachFaultSelector::default(),
        )?;
        let hybrid = prepare_detach_hybrid_materializer(&traversal)?;
        // Discovery already owns this exact node cohort. Reserve only its
        // immutable map owners, without revisiting the source graph.
        let mut cancellation_maps = BuildVec::new_in(traversal.nodes.allocator().clone());
        cancellation_maps
            .try_reserve_exact(
                traversal
                    .nodes
                    .iter()
                    .filter(|node| node.persistent_map.is_some())
                    .count(),
            )
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        Ok(RegionSetFragmentDetachSession {
            identity,
            roots,
            traversal,
            hybrid,
            cancellation_maps,
        })
    }

    /// Detach a new persistent-term key/value area without inherited origins.
    ///
    /// This chooses OTP's `copy_literals` purpose before any bounded child
    /// materialization or final sealing. Ordinary detach keeps its origins.
    ///
    /// # Errors
    /// Returns the original detach admission rejection before publication.
    #[doc(hidden)]
    pub fn start_persistent_term_root_batch_detach(
        &self,
        lease: &SchedulerTermLease,
        roots: Vec<ExecutionWord>,
    ) -> Result<RegionSetFragmentDetachSession, RegionSetFragmentDetachRejection> {
        let mut session = self.start_fragment_root_batch_detach(lease, roots)?;
        session.traversal.copy_literals = true;
        Ok(session)
    }

    /// Advance at most one charged unit of a suspended Fragment detach.
    #[doc(hidden)]
    pub fn advance_fragment_root_batch_detach(
        &self,
        lease: &SchedulerTermLease,
        session: &mut RegionSetFragmentDetachSession,
    ) -> Result<RegionSetFragmentDetachProgress, RegionSetFragmentDetachRejection> {
        lease
            .validate_region_set_detach_open()
            .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
        advance_detach_hybrid_materializer(
            self,
            lease,
            &session.roots,
            &mut session.traversal,
            &mut session.hybrid,
            &mut session.cancellation_maps,
        )
    }

    /// Reserve the exact unchanged semantic capacity requested by progress.
    #[doc(hidden)]
    pub fn try_reserve_fragment_root_batch_detach_capacity(
        &self,
        session: &mut RegionSetFragmentDetachSession,
        need: RegionSetFragmentDetachCapacityNeed,
    ) -> Result<(), RegionSetFragmentDetachRejection> {
        let workspace = &mut session
            .hybrid
            .current
            .as_mut()
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
            .workspace;
        let result = match need {
            RegionSetFragmentDetachCapacityNeed::Pair => {
                workspace.try_reserve_pending_pair_capacity()
            }
            RegionSetFragmentDetachCapacityNeed::Binding => {
                workspace.try_reserve_pending_binding_capacity()
            }
            RegionSetFragmentDetachCapacityNeed::ResidentIdentity => {
                workspace.try_reserve_pending_resident_identity_capacity()
            }
            RegionSetFragmentDetachCapacityNeed::HybridSchedule => {
                workspace.try_reserve_pending_hybrid_schedule_capacity()
            }
        };
        result.map_err(|rejection| match rejection {
            PreparedMapUpdateSemanticPlanRejection::Allocation => {
                RegionSetFragmentDetachRejection::AllocationFailure
            }
            _ => RegionSetFragmentDetachRejection::OwnerStorageInvariant,
        })
    }

    /// Add one nil root placeholder for the exact unchanged snapshot Need.
    #[doc(hidden)]
    pub fn prepare_fragment_root_batch_detach_semantic_root(
        &self,
        session: &mut RegionSetFragmentDetachSession,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), RegionSetFragmentDetachRejection> {
        let current = session
            .hybrid
            .current
            .as_mut()
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        let (pending, role) = current
            .pending_need
            .as_mut()
            .filter(|(pending, _)| pending.matches(need))
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        if role.is_some() || !current.workspace.expects_resident_semantic_root(pending) {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
        current
            .semantic_roots
            .try_reserve(1)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        let semantic = current.semantic_roots.len();
        current.semantic_roots.push(ExecutionWord::nil());
        *role = Some(
            semantic
                .checked_add(1)
                .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
        );
        Ok(())
    }

    /// Fill and bind one already inventoried semantic-root placeholder.
    #[doc(hidden)]
    pub fn fulfill_fragment_root_batch_detach_semantic_root(
        &self,
        lease: &SchedulerTermLease,
        session: &mut RegionSetFragmentDetachSession,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), RegionSetFragmentDetachRejection> {
        let current = session
            .hybrid
            .current
            .as_mut()
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        let (pending, role) = current
            .pending_need
            .as_ref()
            .filter(|(pending, _)| pending.matches(need))
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        let role = role.ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        let source = session
            .traversal
            .nodes
            .get(current.node_ordinal)
            .map(|node| node.word)
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        let placeholder = current
            .semantic_roots
            .get_mut(
                role.checked_sub(1)
                    .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?,
            )
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        self.fulfill_map_update_resident_semantic_root(
            lease,
            source,
            detach_hybrid_generation(current.hybrid_ordinal)?,
            0,
            pending,
            placeholder,
        )
        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        current
            .workspace
            .bind_resident_semantic_root(pending, role)
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        current.pending_need = None;
        Ok(())
    }

    /// Rebind source-relative checkpoints after the caller rewrites all roots.
    #[doc(hidden)]
    pub fn refresh_fragment_root_batch_detach_after_collection(
        &self,
        lease: &SchedulerTermLease,
        session: &mut RegionSetFragmentDetachSession,
    ) -> Result<usize, RegionSetFragmentDetachRejection> {
        let observed = self
            .root_scan_identity(lease)
            .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
        if session.identity.same_publication(&observed) {
            return Ok(0);
        }
        let work_charged = session.root_count();
        refresh_detach_traversal_after_collection(self, &mut session.traversal)?;
        if let Some(current) = &mut session.hybrid.current {
            let source = [session
                .traversal
                .nodes
                .get(current.node_ordinal)
                .map(|node| node.word)
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?];
            self.refresh_map_update_candidate_semantics_after_collection(
                lease,
                detach_hybrid_generation(current.hybrid_ordinal)?,
                &mut current.workspace,
                &source,
                &current.semantic_roots,
            )
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        }
        session.identity = observed;
        Ok(work_charged)
    }

    /// Consume a completed session and publish its one final Fragment owner.
    #[doc(hidden)]
    pub fn finish_fragment_root_batch_detach(
        &mut self,
        lease: &SchedulerTermLease,
        session: RegionSetFragmentDetachSession,
    ) -> Result<RegionSetFragmentDetachCommit, RegionSetFragmentDetachRejection> {
        if !session.hybrid.replacements_applied || session.hybrid.current.is_some() {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
        let RegionSetFragmentDetachSession {
            identity: _,
            roots,
            traversal,
            hybrid,
            cancellation_maps: _,
        } = session;
        let mut commit = seal_region_set_detach_traversal(
            self,
            lease,
            &roots,
            traversal,
            RegionSetFragmentDetachFaultSelector::default(),
        )?;
        if !hybrid.active_writable_slots.is_empty() {
            let mut active = commit.active_writable_slots.into_vec();
            active
                .try_reserve(hybrid.active_writable_slots.len())
                .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
            active.extend(hybrid.active_writable_slots);
            active.sort_unstable();
            active.dedup();
            commit.active_writable_slots = active.into_boxed_slice();
        }
        self.pin_active_writable_slots(&commit.active_writable_slots);
        Ok(commit)
    }

    /// Retire a suspended detach without changing the source owner.
    #[doc(hidden)]
    pub fn cancel_fragment_root_batch_detach(&self, session: RegionSetFragmentDetachSession) {
        drop(session);
    }

    #[doc(hidden)]
    pub fn detach_fragment_root_batch(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
    ) -> Result<RegionSetFragmentDetachCommit, RegionSetFragmentDetachRejection> {
        if roots.is_empty() {
            return Err(RegionSetFragmentDetachRejection::ZeroRoots);
        }
        lease
            .validate_region_set_detach_open()
            .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
        for (index, root) in roots.iter().copied().enumerate() {
            self.shallow_validate_root_word(&identity, root)
                .map_err(|rejection| RegionSetFragmentDetachRejection::Root { index, rejection })?;
        }
        let commit = detach_region_set_root_batch(
            self,
            lease,
            roots,
            RegionSetFragmentDetachFaultSelector::default(),
        )?;
        self.pin_active_writable_slots(&commit.active_writable_slots);
        Ok(commit)
    }

    /// Pin an active writable backing when bit-syntax matching starts.
    ///
    /// OTP pins at match-context admission, not when a read-only subbinary is
    /// created. The source window itself stays readable after this operation;
    /// only its writer epoch loses authority. `Ok(false)` means the admitted
    /// root is not a binary or bitstring and no state changed.
    #[doc(hidden)]
    pub fn pin_writable_binary_for_match_context(
        &mut self,
        word: ExecutionWord,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.validate_owner_term_word(word)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let source = LiveB5Source::open(self)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let DecodedExecutionWord::Direct(reference) = word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        else {
            return Ok(false);
        };
        let (space, index, kind) = source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        if kind != DirectKind::Boxed {
            return Ok(false);
        }
        let header = match source
            .word(space, index)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            .decode_control()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            ObjectStorageControl::Header(header) => header,
            _ => return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed),
        };
        if !matches!(header.kind(), ObjectKind::Binary | ObjectKind::BitBinary) {
            return Ok(false);
        }
        let window = source
            .validate_binary_window(space, index, header)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let Some(lease) = window.lease else {
            return Ok(true);
        };
        drop(source);
        self.pin_active_writable_slots(&[lease.slot_index]);
        Ok(true)
    }

    /// Detach one exact owner-joined value into move-only ownership.
    ///
    /// Immediates are classified and minted inside the RegionSet. Compound
    /// values use the one-root inverse copier and retain that exact selected
    /// root without publishing a shared owner or exposing its coordinate.
    #[doc(hidden)]
    pub fn detach_term(
        &mut self,
        lease: &SchedulerTermLease,
        root: ExecutionWord,
    ) -> Result<DetachedTerm, RegionSetDetachedTermDetachRejection> {
        let role = self
            .with_owner_term_ref(root, |term| term.detached_message_role())
            .map_err(RegionSetDetachedTermDetachRejection::Source)?
            .map_err(RegionSetDetachedTermDetachRejection::Projection)?;
        match role {
            RegionSetDetachedMessageRolePlan::Inline(value) => Ok(DetachedTerm::from_inline(value)),
            RegionSetDetachedMessageRolePlan::Compound(root) => {
                let detached = self
                    .detach_fragment_root_batch(lease, &[root])
                    .map_err(RegionSetDetachedTermDetachRejection::Fragment)?;
                detached
                    .fragment
                    .into_detached_root(0)
                    .map_err(|_| RegionSetDetachedTermDetachRejection::RootCardinality)
            }
        }
    }

    /// Classify and detach one payload plus optional live trace label.
    ///
    /// Exact `{io_reply, ReplyAs, Reply}` payloads with the supplied canonical
    /// tag and an ordinary same-VM Internal reference export `Reply` as one
    /// additional declared root. Classification and child extraction happen
    /// inside this unchanged source-owner borrow. No child word, address, or
    /// Fragment coordinate escapes. External, foreign, MagicRef, malformed,
    /// and nonmatching payloads detach only their ordinary message roots.
    #[doc(hidden)]
    pub fn detach_process_message_root_batch(
        &mut self,
        lease: &SchedulerTermLease,
        payload: ExecutionWord,
        live_label: Option<ExecutionWord>,
        io_reply_tag: &AtomIndex,
    ) -> Result<RegionSetDetachedMessageCommit, RegionSetFragmentDetachRejection> {
        lease
            .validate_region_set_detach_open()
            .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
        self.shallow_validate_root_word(&identity, payload)
            .map_err(|rejection| RegionSetFragmentDetachRejection::Root {
                index: 0,
                rejection,
            })?;
        if let Some(label) = live_label {
            self.shallow_validate_root_word(&identity, label)
                .map_err(|rejection| RegionSetFragmentDetachRejection::Root {
                    index: 1,
                    rejection,
                })?;
        }
        let marker = self
            .publication_marker()
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        let (payload, io_reply) = self
            .with_owner_term_ref(
                payload,
                |message| -> Result<
                    RegionSetDetachedMessagePlan,
                    RegionSetTermProjectionRejection,
                > {
                    let payload = message.detached_message_role()?;
                    let Some(3) = message.tuple_arity()? else {
                        return Ok((payload, None));
                    };
                    let tag_matches = message
                        .with_tuple_element(0, |tag| {
                            tag.atom_registry_index().is_some_and(|index| {
                                crate::atom_registry::resolve(index)
                                    .is_some_and(|entry| entry.atom_index() == io_reply_tag)
                            })
                        })?
                        .unwrap_or(false);
                    if !tag_matches {
                        return Ok((payload, None));
                    }
                    let reply_as = match message.with_tuple_element(1, |candidate| {
                        candidate.with_ordinary_ref(|reference| {
                            reference
                                .internal_domain()
                                .filter(|vm| marker.belongs_to_vm(vm))
                                .map(|_| reference.clone())
                        })
                    })? {
                        Some(projected) => projected?.flatten(),
                        None => None,
                    };
                    let Some(reply_as) = reply_as else {
                        return Ok((payload, None));
                    };
                    let (reply, positive_integer) = match message
                        .with_tuple_element(2, |reply| {
                            Ok((reply.detached_message_role()?, reply.is_positive_integer()?))
                        })? {
                        Some(projected) => projected?,
                        None => {
                            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                        }
                    };
                    Ok((payload, Some((reply_as, reply, positive_integer))))
                },
            )
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;

        let live_label = live_label
            .map(|label| {
                self.with_owner_term_ref(label, |label| label.detached_message_role())
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)
            })
            .transpose()?;
        let mut compound_roots = [ExecutionWord::nil(); 3];
        let mut compound_root_count = 0_usize;
        let mut bind_role = |role| match role {
            RegionSetDetachedMessageRolePlan::Inline(inline) => {
                RegionSetDetachedMessageRole::Inline(inline)
            }
            RegionSetDetachedMessageRolePlan::Compound(word) => {
                let ordinal = compound_root_count;
                compound_roots[ordinal] = word;
                compound_root_count += 1;
                RegionSetDetachedMessageRole::FragmentRoot(ordinal)
            }
        };
        let payload = bind_role(payload);
        let live_label = live_label.map(&mut bind_role);
        let io_reply =
            io_reply.map(
                |(reply_as, reply, positive_integer)| RegionSetDetachedIoReply {
                    reply_as,
                    body: bind_role(reply),
                    positive_integer,
                },
            );
        let (fragment, report) = if compound_root_count == 0 {
            (None, None)
        } else {
            let detached =
                self.detach_fragment_root_batch(lease, &compound_roots[..compound_root_count])?;
            (Some(detached.fragment), Some(detached.report))
        };
        Ok(RegionSetDetachedMessageCommit {
            fragment,
            report,
            payload,
            live_label,
            io_reply,
        })
    }

    #[cfg(test)]
    pub(super) fn detach_fragment_root_batch_with_fault(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        fault: RegionSetFragmentDetachFaultPoint,
    ) -> Result<RegionSetFragmentDetachCommit, RegionSetFragmentDetachRejection> {
        if roots.is_empty() {
            return Err(RegionSetFragmentDetachRejection::ZeroRoots);
        }
        lease
            .validate_region_set_detach_open()
            .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
        for (index, root) in roots.iter().copied().enumerate() {
            self.shallow_validate_root_word(&identity, root)
                .map_err(|rejection| RegionSetFragmentDetachRejection::Root { index, rejection })?;
        }
        let commit = detach_region_set_root_batch(
            self,
            lease,
            roots,
            RegionSetFragmentDetachFaultSelector::selected(fault),
        )?;
        self.pin_active_writable_slots(&commit.active_writable_slots);
        Ok(commit)
    }

    #[cfg(test)]
    pub(super) fn install_fragment_root_batch_with_fault(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        fragment: SealedUniqueFragment,
        expected_exported_roots: usize,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        fault: FragmentHeapCopyFaultPoint,
    ) -> Result<RegionSetFragmentInstallCommit, RegionSetFragmentInstallFailure> {
        self.install_fragment_root_batch_inner(
            lease,
            existing_roots,
            fragment,
            expected_exported_roots,
            binary_vheap_base,
            FragmentHeapCopyFaultSelector::selected(fault),
        )
    }

    pub(super) fn install_fragment_root_batch_inner(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        fragment: SealedUniqueFragment,
        expected_exported_roots: usize,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        copy_faults: FragmentHeapCopyFaultSelector,
    ) -> Result<RegionSetFragmentInstallCommit, RegionSetFragmentInstallFailure> {
        let transit = self
            .prepare_fragment_heap_copy_transit(lease, fragment)
            .map_err(|failure| RegionSetFragmentInstallFailure {
                rejection: map_fragment_install_rejection(failure.rejection),
                retirement_incident: failure.retirement_incident.is_some(),
            })?;
        self.install_fragment_transit_inner(
            lease,
            existing_roots,
            transit,
            expected_exported_roots,
            binary_vheap_base,
            None,
            None,
            copy_faults,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the atomic install boundary keeps its checked root, source, policy, and fault inputs explicit"
    )]
    pub(super) fn install_fragment_transit_inner(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        transit: FragmentHeapCopyTransit,
        expected_exported_roots: usize,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        module_literal_hamt_state: Option<Option<usize>>,
        incoming_message_allocation: Option<RegionSetIncomingMessageAllocation>,
        copy_faults: FragmentHeapCopyFaultSelector,
    ) -> Result<RegionSetFragmentInstallCommit, RegionSetFragmentInstallFailure> {
        let identity = match self.root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(rejection) => {
                return Err(RegionSetFragmentInstallFailure {
                    rejection: RegionSetFragmentInstallRejection::TermDomain(rejection),
                    retirement_incident: transit.retire_contained(),
                });
            }
        };
        for (index, root) in existing_roots.iter().copied().enumerate() {
            if let Err(rejection) = self.shallow_validate_root_word(&identity, root) {
                return Err(RegionSetFragmentInstallFailure {
                    rejection: RegionSetFragmentInstallRejection::Root { index, rejection },
                    retirement_incident: transit.retire_contained(),
                });
            }
        }
        let handle = self
            .handle
            .take()
            .expect("a stopped ProcessHeap retains its sole RegionSet owner");
        let owner = Self {
            handle: Some(handle),
        };
        match owner.install_fragment_copy_inner(
            lease,
            existing_roots,
            transit,
            binary_vheap_base,
            Some(expected_exported_roots),
            module_literal_hamt_state,
            incoming_message_allocation,
            copy_faults,
        ) {
            Ok(mut success) => {
                self.handle = success.owner.handle.take();
                Ok(RegionSetFragmentInstallCommit {
                    rewritten_existing_roots: success.existing_roots,
                    report: RegionSetFragmentInstallReport {
                        imported_allocation_words: success.imported_allocation_words,
                        exported_roots: success.exported_roots.len(),
                        replacement_young_binary_words: success.replacement_young_binary_words,
                        replacement_old_binary_words: success.replacement_old_binary_words,
                        imported_young_binary_words: success.imported_binary_vheap.young_words,
                        imported_young_binary_leases: success.imported_binary_vheap.young_leases,
                        placed_in_fragment: success.placed_in_fragment,
                    },
                    exported_roots: success.exported_roots,
                    retirement_incident: success.retirement_incident.is_some(),
                })
            }
            Err(mut failure) => {
                self.handle = failure.owner.handle.take();
                Err(RegionSetFragmentInstallFailure {
                    rejection: map_fragment_install_rejection(failure.rejection),
                    retirement_incident: failure.retirement_incident.is_some(),
                })
            }
        }
    }

    pub(super) fn begin_fragment_heap_copy(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<
        (
            FragmentHeapCopyDestination,
            crate::execution_word::term_domain::FragmentHeapCopyBinding,
        ),
        TermDomainClockRejection,
    > {
        let marker = self
            .publication_marker()
            .map_err(|_| TermDomainClockRejection::DomainMismatch)?;
        Ok((
            marker.fragment_heap_copy_destination(lease)?,
            marker.fragment_heap_copy_binding(lease)?,
        ))
    }

    pub(super) fn prepare_fragment_heap_copy_transit(
        &self,
        lease: &SchedulerTermLease,
        fragment: SealedUniqueFragment,
    ) -> Result<FragmentHeapCopyTransit, FragmentHeapCopyTransitFailure> {
        let (_, binding) = match self.begin_fragment_heap_copy(lease) {
            Ok(pair) => pair,
            Err(rejection) => {
                let terminal = fragment.reject_heap_copy_destination(rejection);
                return Err(FragmentHeapCopyTransitFailure {
                    rejection: if terminal.accounting_panicked {
                        FragmentHeapCopyRejection::Admission(
                            FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                        )
                    } else {
                        FragmentHeapCopyRejection::TermDomain(rejection)
                    },
                    retirement_incident: terminal
                        .retirement_panicked
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };
        fragment.into_heap_copy_transit(binding).map_err(
            |FragmentHeapCopyTransferFailure {
                 rejection,
                 retirement_panicked,
             }| FragmentHeapCopyTransitFailure {
                rejection: match rejection {
                    FragmentHeapCopyTransferRejection::Transfer(rejection) => {
                        FragmentHeapCopyRejection::Transfer(rejection)
                    }
                    FragmentHeapCopyTransferRejection::AccountingPanicked => {
                        FragmentHeapCopyRejection::Admission(
                            FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                        )
                    }
                },
                retirement_incident: retirement_panicked
                    .then_some(B5RetirementIncident::FragmentSource),
            },
        )
    }

    pub(super) fn prepare_selected_fragment_heap_copy_transit(
        &self,
        lease: &SchedulerTermLease,
        selected: SelectedUniqueFragmentRoot,
    ) -> Result<FragmentHeapCopyTransit, FragmentHeapCopyTransitFailure> {
        let (_, binding) = match self.begin_fragment_heap_copy(lease) {
            Ok(pair) => pair,
            Err(rejection) => {
                let terminal = selected.reject_heap_copy_destination(rejection);
                return Err(FragmentHeapCopyTransitFailure {
                    rejection: if terminal.accounting_panicked {
                        FragmentHeapCopyRejection::Admission(
                            FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                        )
                    } else {
                        FragmentHeapCopyRejection::TermDomain(rejection)
                    },
                    retirement_incident: terminal
                        .retirement_panicked
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };
        selected.into_heap_copy_transit(binding).map_err(
            |FragmentHeapCopyTransferFailure {
                 rejection,
                 retirement_panicked,
             }| FragmentHeapCopyTransitFailure {
                rejection: match rejection {
                    FragmentHeapCopyTransferRejection::Transfer(rejection) => {
                        FragmentHeapCopyRejection::Transfer(rejection)
                    }
                    FragmentHeapCopyTransferRejection::AccountingPanicked => {
                        FragmentHeapCopyRejection::Admission(
                            FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                        )
                    }
                },
                retirement_incident: retirement_panicked
                    .then_some(B5RetirementIncident::FragmentSource),
            },
        )
    }

    pub(super) fn prepare_shared_fragment_heap_copy_transit(
        &self,
        lease: &SchedulerTermLease,
        selected: SharedFragmentRoot,
    ) -> Result<FragmentHeapCopyTransit, FragmentHeapCopyTransitFailure> {
        let (_, binding) = match self.begin_fragment_heap_copy(lease) {
            Ok(pair) => pair,
            Err(rejection) => {
                let terminal = selected.reject_heap_copy_destination(rejection);
                return Err(FragmentHeapCopyTransitFailure {
                    rejection: FragmentHeapCopyRejection::TermDomain(rejection),
                    retirement_incident: terminal
                        .retirement_panicked
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };
        Ok(selected.into_heap_copy_transit(binding))
    }

    pub(super) fn prepare_selected_fragment_batch_heap_copy_transit(
        &self,
        lease: &SchedulerTermLease,
        selected: SelectedUniqueFragmentRootBatch,
    ) -> Result<FragmentHeapCopyTransit, FragmentHeapCopyTransitFailure> {
        let (_, binding) = match self.begin_fragment_heap_copy(lease) {
            Ok(pair) => pair,
            Err(rejection) => {
                let terminal = selected.reject_heap_copy_destination(rejection);
                return Err(FragmentHeapCopyTransitFailure {
                    rejection: if terminal.accounting_panicked {
                        FragmentHeapCopyRejection::Admission(
                            FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                        )
                    } else {
                        FragmentHeapCopyRejection::TermDomain(rejection)
                    },
                    retirement_incident: terminal
                        .retirement_panicked
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };
        selected.into_heap_copy_transit(binding).map_err(
            |FragmentHeapCopyTransferFailure {
                 rejection,
                 retirement_panicked,
             }| FragmentHeapCopyTransitFailure {
                rejection: match rejection {
                    FragmentHeapCopyTransferRejection::Transfer(rejection) => {
                        FragmentHeapCopyRejection::Transfer(rejection)
                    }
                    FragmentHeapCopyTransferRejection::AccountingPanicked => {
                        FragmentHeapCopyRejection::Admission(
                            FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                        )
                    }
                },
                retirement_incident: retirement_panicked
                    .then_some(B5RetirementIncident::FragmentSource),
            },
        )
    }

    #[allow(
        clippy::result_large_err,
        reason = "typed failure returns the exact B5 owner and root cohort without boxing"
    )]
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "exercised only by the dreamvm-term tests")
    )]
    pub(super) fn install_fragment_copy(
        self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        transit: FragmentHeapCopyTransit,
    ) -> Result<FragmentHeapCopySuccess, FragmentHeapCopyFailure> {
        self.install_fragment_copy_inner(
            lease,
            existing_roots,
            transit,
            RegionSetFragmentInstallVHeapBase::default(),
            None,
            None,
            None,
            FragmentHeapCopyFaultSelector::default(),
        )
    }

    #[cfg(test)]
    #[allow(
        clippy::result_large_err,
        reason = "fault injection preserves the exact owner-return transaction shape"
    )]
    pub(super) fn install_fragment_copy_with_fault(
        self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        transit: FragmentHeapCopyTransit,
        fault: FragmentHeapCopyFaultPoint,
    ) -> Result<FragmentHeapCopySuccess, FragmentHeapCopyFailure> {
        self.install_fragment_copy_inner(
            lease,
            existing_roots,
            transit,
            RegionSetFragmentInstallVHeapBase::default(),
            None,
            None,
            None,
            FragmentHeapCopyFaultSelector::selected(fault),
        )
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::result_large_err,
        reason = "the atomic install boundary keeps checked inputs explicit and returns exact owner authority"
    )]
    pub(super) fn install_fragment_copy_inner(
        mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        transit: FragmentHeapCopyTransit,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        expected_exported_roots: Option<usize>,
        module_literal_hamt_state: Option<Option<usize>>,
        incoming_message_allocation: Option<RegionSetIncomingMessageAllocation>,
        copy_faults: FragmentHeapCopyFaultSelector,
    ) -> Result<FragmentHeapCopySuccess, FragmentHeapCopyFailure> {
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.fragment_copy_attempts += 1);
        let (destination, _) = match self.begin_fragment_heap_copy(lease) {
            Ok(pair) => pair,
            Err(rejection) => {
                let terminal = transit.reject_destination_clock(rejection);
                return Err(FragmentHeapCopyFailure {
                    owner: self,
                    existing_roots,
                    rejection: if terminal.accounting_panicked {
                        FragmentHeapCopyRejection::Admission(
                            FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                        )
                    } else {
                        FragmentHeapCopyRejection::TermDomain(rejection)
                    },
                    retirement_incident: terminal
                        .retirement_panicked
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };
        let source = match transit.into_heap_copy_source(&destination) {
            Ok(source) => source,
            Err(FragmentHeapCopyAdmissionFailure {
                rejection,
                retirement_panicked,
            }) => {
                return Err(FragmentHeapCopyFailure {
                    owner: self,
                    existing_roots,
                    rejection: FragmentHeapCopyRejection::Admission(rejection),
                    retirement_incident: retirement_panicked
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };

        let prepared = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.prepare_fragment_heap_copy(
                lease,
                &destination,
                &existing_roots,
                &source,
                binary_vheap_base,
                expected_exported_roots,
                module_literal_hamt_state,
                incoming_message_allocation,
                &copy_faults,
            )
        })) {
            Ok(Ok(prepared)) => prepared,
            Ok(Err(rejection)) => {
                let retirement_incident = source
                    .retire_contained()
                    .then_some(B5RetirementIncident::FragmentSource);
                return Err(FragmentHeapCopyFailure {
                    owner: self,
                    existing_roots,
                    rejection,
                    retirement_incident,
                });
            }
            Err(payload) => {
                core::mem::forget(payload);
                let retirement_incident = source
                    .retire_contained()
                    .then_some(B5RetirementIncident::FragmentSource);
                return Err(FragmentHeapCopyFailure {
                    owner: self,
                    existing_roots,
                    rejection: FragmentHeapCopyRejection::PreparationPanicked,
                    retirement_incident,
                });
            }
        };
        if let Err(rejection) = copy_faults.check(FragmentHeapCopyFaultPoint::BeforeFinalMatch) {
            drop(prepared);
            let retirement_incident = source
                .retire_contained()
                .then_some(B5RetirementIncident::FragmentSource);
            return Err(FragmentHeapCopyFailure {
                owner: self,
                existing_roots,
                rejection,
                retirement_incident,
            });
        }
        let marker = self
            .publication_marker()
            .expect("a stopped copy retains one live B5 allocation");
        match marker.validate_fragment_heap_copy_destination(&destination, lease) {
            Ok(()) => {}
            Err(rejection) => {
                drop(prepared);
                let retirement_incident = source
                    .retire_contained()
                    .then_some(B5RetirementIncident::FragmentSource);
                return Err(FragmentHeapCopyFailure {
                    owner: self,
                    existing_roots,
                    rejection: FragmentHeapCopyRejection::Admission(
                        FragmentHeapCopyAdmissionRejection::Binding(rejection),
                    ),
                    retirement_incident,
                });
            }
        }
        if let Err(rejection) = copy_faults.check(FragmentHeapCopyFaultPoint::BeforeSwap) {
            drop(prepared);
            let retirement_incident = source
                .retire_contained()
                .then_some(B5RetirementIncident::FragmentSource);
            return Err(FragmentHeapCopyFailure {
                owner: self,
                existing_roots,
                rejection,
                retirement_incident,
            });
        }
        #[cfg(test)]
        if copy_faults.panics_on_source_retirement() {
            arm_fragment_heap_copy_retire_panic_for_test();
        }

        let (
            existing_roots,
            exported_roots,
            imported_binary_vheap,
            imported_allocation_words,
            replacement_young_binary_words,
            replacement_old_binary_words,
            retirement_incident,
            placed_in_fragment,
        ) = self.commit_prepared_fragment_copy(prepared, existing_roots);
        #[cfg(test)]
        update_test_lifecycle(|snapshot| {
            snapshot.fragment_copy_commits += 1;
        });
        let source_incident = source
            .retire_contained()
            .then_some(B5RetirementIncident::FragmentSource);
        Ok(FragmentHeapCopySuccess {
            imported_allocation_words,
            owner: self,
            existing_roots,
            exported_roots,
            imported_binary_vheap,
            replacement_young_binary_words,
            replacement_old_binary_words,
            retirement_incident: retirement_incident.or(source_incident),
            placed_in_fragment,
        })
    }

    #[allow(
        clippy::unnecessary_fold,
        clippy::result_large_err,
        reason = "all sources must retire on rejection and the typed failure returns exact owner authority"
    )]
    pub(super) fn install_multi_fragment_copy_with_output(
        mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        transits: Vec<FragmentHeapCopyTransit>,
        mut output_plan: MultiFragmentOutputPlan,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        import_faults: &OwnedTermImportBatchFaultSelector,
    ) -> Result<MultiFragmentHeapCopySuccess, MultiFragmentHeapCopyFailure> {
        fn retire_sources(sources: Vec<FragmentHeapCopySource>) -> bool {
            sources.into_iter().fold(false, |incident, source| {
                source.retire_contained() || incident
            })
        }

        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.fragment_copy_attempts += 1);
        let (destination, _) = match self.begin_fragment_heap_copy(lease) {
            Ok(pair) => pair,
            Err(rejection) => {
                let retirement_incident = transits.into_iter().fold(false, |incident, transit| {
                    let terminal = transit.reject_destination_clock(rejection);
                    terminal.retirement_panicked || incident
                });
                return Err(MultiFragmentHeapCopyFailure {
                    owner: self,
                    rejection: FragmentHeapCopyRejection::TermDomain(rejection),
                    retirement_incident: retirement_incident
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };
        let source_count = transits.len();
        let mut sources = Vec::new();
        if sources.try_reserve_exact(source_count).is_err()
            || !has_exact_capacity(&sources, source_count)
        {
            let retirement_incident = transits.into_iter().fold(false, |incident, transit| {
                transit.retire_contained() || incident
            });
            return Err(MultiFragmentHeapCopyFailure {
                owner: self,
                rejection: FragmentHeapCopyRejection::Allocation,
                retirement_incident: retirement_incident
                    .then_some(B5RetirementIncident::FragmentSource),
            });
        }
        let mut remaining = transits.into_iter();
        while let Some(transit) = remaining.next() {
            match transit.into_heap_copy_source(&destination) {
                Ok(source) => sources.push(source),
                Err(FragmentHeapCopyAdmissionFailure {
                    rejection,
                    retirement_panicked,
                }) => {
                    let retirement_incident = retire_sources(sources)
                        || remaining.fold(false, |incident, transit| {
                            transit.retire_contained() || incident
                        })
                        || retirement_panicked;
                    return Err(MultiFragmentHeapCopyFailure {
                        owner: self,
                        rejection: FragmentHeapCopyRejection::Admission(rejection),
                        retirement_incident: retirement_incident
                            .then_some(B5RetirementIncident::FragmentSource),
                    });
                }
            }
        }

        let copy_faults = import_faults.copy_selector();
        let prepared = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.prepare_multi_fragment_heap_copy(
                lease,
                &destination,
                &existing_roots,
                &mut sources,
                binary_vheap_base,
                &mut output_plan,
                &copy_faults,
                import_faults,
            )
        })) {
            Ok(Ok(prepared)) => prepared,
            Ok(Err(rejection)) => {
                let retirement_incident = retire_sources(sources);
                return Err(MultiFragmentHeapCopyFailure {
                    owner: self,
                    rejection,
                    retirement_incident: retirement_incident
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
            Err(payload) => {
                core::mem::forget(payload);
                let retirement_incident = retire_sources(sources);
                return Err(MultiFragmentHeapCopyFailure {
                    owner: self,
                    rejection: FragmentHeapCopyRejection::PreparationPanicked,
                    retirement_incident: retirement_incident
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };
        let (prepared, source_root_counts) = prepared;
        if let Err(rejection) = copy_faults.check(FragmentHeapCopyFaultPoint::BeforeFinalMatch) {
            drop(prepared);
            let retirement_incident = retire_sources(sources);
            return Err(MultiFragmentHeapCopyFailure {
                owner: self,
                rejection,
                retirement_incident: retirement_incident
                    .then_some(B5RetirementIncident::FragmentSource),
            });
        }
        let marker = self
            .publication_marker()
            .expect("a stopped multi-source copy retains one live B5 allocation");
        if let Err(rejection) = marker.validate_fragment_heap_copy_destination(&destination, lease)
        {
            drop(prepared);
            let retirement_incident = retire_sources(sources);
            return Err(MultiFragmentHeapCopyFailure {
                owner: self,
                rejection: FragmentHeapCopyRejection::Admission(
                    FragmentHeapCopyAdmissionRejection::Binding(rejection),
                ),
                retirement_incident: retirement_incident
                    .then_some(B5RetirementIncident::FragmentSource),
            });
        }
        if let Err(rejection) = copy_faults.check(FragmentHeapCopyFaultPoint::BeforeSwap) {
            drop(prepared);
            let retirement_incident = retire_sources(sources);
            return Err(MultiFragmentHeapCopyFailure {
                owner: self,
                rejection,
                retirement_incident: retirement_incident
                    .then_some(B5RetirementIncident::FragmentSource),
            });
        }
        #[cfg(test)]
        if copy_faults.panics_on_source_retirement() {
            arm_fragment_heap_copy_retire_panic_for_test();
        }

        let (
            existing_roots,
            exported_roots,
            imported_binary_vheap,
            imported_allocation_words,
            replacement_young_binary_words,
            replacement_old_binary_words,
            retirement_incident,
            placed_in_fragment,
        ) = self.commit_prepared_fragment_copy(prepared, existing_roots);
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.fragment_copy_commits += 1);
        let source_incident =
            retire_sources(sources).then_some(B5RetirementIncident::FragmentSource);
        Ok(MultiFragmentHeapCopySuccess {
            imported_allocation_words,
            owner: self,
            existing_roots,
            exported_roots,
            source_root_counts,
            imported_binary_vheap,
            replacement_young_binary_words,
            replacement_old_binary_words,
            retirement_incident: retirement_incident.or(source_incident),
            placed_in_fragment,
        })
    }

    #[allow(
        clippy::type_complexity,
        reason = "the prepared transaction returns the exact root cohort and accounting without another owner"
    )]
    fn commit_prepared_fragment_copy(
        &mut self,
        prepared: PreparedFragmentCopy,
        original_roots: Box<[ExecutionWord]>,
    ) -> (
        Box<[ExecutionWord]>,
        Box<[ExecutionWord]>,
        B5BinaryVHeapScan,
        usize,
        usize,
        usize,
        Option<B5RetirementIncident>,
        bool,
    ) {
        match prepared {
            PreparedFragmentCopy::Replacement(prepared) => {
                let mut candidate = prepared.candidate;
                let incident = self.commit_stopped_replacement(
                    &mut candidate,
                    prepared.retirement,
                    "a validated Fragment copy publishes one handle",
                );
                let placed_in_fragment =
                    matches!(prepared.placement, HeapObjectPlacement::Fragment)
                        && prepared.imported_allocation_words > 0;
                (
                    prepared.existing_roots,
                    prepared.exported_roots,
                    prepared.imported_binary_vheap,
                    prepared.imported_allocation_words,
                    prepared.replacement_young_binary_words,
                    prepared.replacement_old_binary_words,
                    incident,
                    placed_in_fragment,
                )
            }
            PreparedFragmentCopy::DirectGraphAppend(prepared) => {
                let tail = PreparedTermBuildTail {
                    starts: PreparedTermTailStarts::Borrowed(&prepared.starts),
                    ..prepared.tail
                };
                self.commit_prepared_term_tail_with_literal_origins(tail, prepared.literal_origins);
                let placed_in_fragment =
                    matches!(prepared.tail.placement, HeapObjectPlacement::Fragment)
                        && prepared.imported_allocation_words > 0;
                (
                    original_roots,
                    prepared.exported_roots,
                    B5BinaryVHeapScan::default(),
                    prepared.imported_allocation_words,
                    prepared.binary_vheap_base.young_binary_words,
                    prepared.binary_vheap_base.old_binary_words,
                    None,
                    placed_in_fragment,
                )
            }
            PreparedFragmentCopy::EmptyMapAppend(mut prepared) => {
                // All allocation, shape, extent, root, fault and binding
                // checks are complete. Move only the qualified empty map
                // into the checked record hole, then use the sole writer.
                let record = ResidentFlatMapDescriptor::new(
                    0,
                    FlatMapPhysicalOrder::CanonicalAtBuild,
                    prepared.map.destination_children.into_boxed_slice(),
                )
                .expect("the checked empty map has no destination children");
                prepared.tail.records[0].1 = Some(PreparedTermBuildTailRecord::Resident(
                    ResidentDescriptorInput::FlatMap(record),
                ));
                self.commit_prepared_term_tail_with_literal_origins(
                    prepared.tail,
                    prepared.literal_origins,
                );
                (
                    original_roots,
                    prepared.exported_roots,
                    B5BinaryVHeapScan::default(),
                    0,
                    prepared.binary_vheap_base.young_binary_words,
                    prepared.binary_vheap_base.old_binary_words,
                    None,
                    false,
                )
            }
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the atomic copy plan keeps destination, roots, source, policy, and fault evidence explicit"
    )]
    fn prepare_fragment_heap_copy(
        &self,
        lease: &SchedulerTermLease,
        destination_stamp: &FragmentHeapCopyDestination,
        existing_roots: &[ExecutionWord],
        fragment: &FragmentHeapCopySource,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        expected_exported_roots: Option<usize>,
        module_literal_hamt_state: Option<Option<usize>>,
        incoming_message_allocation: Option<RegionSetIncomingMessageAllocation>,
        copy_faults: &FragmentHeapCopyFaultSelector,
    ) -> Result<PreparedFragmentCopy, FragmentHeapCopyRejection> {
        copy_faults.check(FragmentHeapCopyFaultPoint::BeforePlanning)?;
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(map_fragment_relocation_rejection)?;
        for word in existing_roots.iter().copied() {
            let decoded = word
                .decode()
                .map_err(|_| FragmentHeapCopyRejection::Destination)?;
            match decoded {
                DecodedExecutionWord::Direct(reference) => {
                    source
                        .direct_coordinate(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| FragmentHeapCopyRejection::Destination)?;
                }
                DecodedExecutionWord::External(reference) => source
                    .validate_external(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| FragmentHeapCopyRejection::Destination)?,
                DecodedExecutionWord::Small(_)
                | DecodedExecutionWord::Atom(_)
                | DecodedExecutionWord::Nil
                | DecodedExecutionWord::NonValue => {}
            }
        }

        let mut plan = FragmentCopyPlan::prepare_qualified(
            fragment,
            source.descriptor.young_len,
            source.descriptor.cold_len,
            copy_faults,
            &source,
            &lease.vm_identity_domain(),
            module_literal_hamt_state.is_some(),
            None,
        )?;
        let new_placement = incoming_message_allocation
            .map_or(HeapObjectPlacement::Heap, |allocation| {
                allocation.placement(plan.direct_message_copy_words())
            });
        if let Some(expected) = expected_exported_roots
            && plan.exported().len() != expected
        {
            return Err(FragmentHeapCopyRejection::ExportedRootCountMismatch {
                expected,
                observed: plan.exported().len(),
            });
        }
        copy_faults.check(FragmentHeapCopyFaultPoint::AfterPlanning)?;
        let young_len = source
            .descriptor
            .young_len
            .checked_add(plan.direct_words)
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        let cold_len = source
            .descriptor
            .cold_len
            .checked_add(plan.descriptor_inputs.len())
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        if cold_len > MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize {
            return Err(FragmentHeapCopyRejection::Capacity);
        }
        if young_len <= source.descriptor.young_capacity
            && cold_len == source.descriptor.cold_len
            && Self::is_direct_fragment_graph(&plan)
        {
            let fragments = core::slice::from_ref(fragment);
            let plans = core::slice::from_ref(&plan);
            let (mut tail, starts, exported_roots) = Self::prepare_direct_fragment_tail(
                &source,
                fragments,
                plans,
                young_len,
                plan.exported().len(),
                copy_faults,
            )?;
            tail.placement = new_placement;
            return Ok(PreparedFragmentCopy::DirectGraphAppend(
                PreparedDirectFragmentAppend {
                    imported_allocation_words: plan.imported_allocation_words,
                    literal_origins: source
                        .prepare_nonmoving_literal_origins(lease, fragments, plans)?,
                    tail,
                    starts,
                    exported_roots,
                    binary_vheap_base,
                },
            ));
        }
        if young_len <= source.descriptor.young_capacity
            && cold_len <= source.descriptor.cold_capacity
            && Self::is_identity_fragment_graph(&plan)
            && let Some(record_plans) = Self::prepare_fragment_tail_record_layout(
                &source,
                core::slice::from_ref(&plan),
                plan.descriptor_inputs.len(),
            )?
        {
            let fragments = core::slice::from_ref(fragment);
            let literal_origins = source.prepare_nonmoving_literal_origins(
                lease,
                fragments,
                core::slice::from_ref(&plan),
            )?;
            let records = Self::prepare_fragment_tail_records(
                &source,
                fragments,
                core::slice::from_mut(&mut plan),
                &record_plans,
                copy_faults,
            )?;
            let (mut tail, starts, exported_roots) = Self::prepare_direct_fragment_tail(
                &source,
                fragments,
                core::slice::from_ref(&plan),
                young_len,
                plan.exported().len(),
                copy_faults,
            )?;
            tail.records = records;
            tail.placement = new_placement;
            tail.cold_end = cold_len;
            return Ok(PreparedFragmentCopy::DirectGraphAppend(
                PreparedDirectFragmentAppend {
                    imported_allocation_words: plan.imported_allocation_words,
                    literal_origins,
                    tail,
                    starts,
                    exported_roots,
                    binary_vheap_base,
                },
            ));
        }
        drop(source);
        let source = LiveB5Source::open(self).map_err(map_fragment_relocation_rejection)?;
        if !source
            .young_range_is_vacant(
                source.descriptor.young_len,
                source.descriptor.young_capacity,
            )
            .map_err(map_fragment_relocation_rejection)?
        {
            return Err(FragmentHeapCopyRejection::Destination);
        }
        // A shape or capacity miss retains the same admitted source and
        // completes the canonical replacement within this install call.
        let descriptor = CanonicalDescriptor {
            young_len,
            young_fragment_words: source
                .descriptor
                .young_fragment_words
                .checked_add(if new_placement == HeapObjectPlacement::Fragment {
                    plan.direct_words
                } else {
                    0
                })
                .ok_or(FragmentHeapCopyRejection::Capacity)?,
            young_survivor_words: source.descriptor.young_survivor_words,
            young_capacity: if young_len > source.descriptor.young_capacity {
                Self::term_build_growth_capacity(source.descriptor, plan.direct_words)
                    .map_err(|_| FragmentHeapCopyRejection::Capacity)?
            } else {
                source.descriptor.young_capacity
            },
            old_len: source.descriptor.old_len,
            old_capacity: source.descriptor.old_capacity,
            cold_len,
            cold_capacity: Self::term_build_cold_capacity(source.descriptor, cold_len)
                .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
        };
        validate_canonical_descriptor_for_build(descriptor)
            .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
        let mut record_kinds = Vec::new();
        record_kinds
            .try_reserve_exact(cold_len)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        record_kinds.extend(source.record_kinds());
        record_kinds.extend(plan.descriptor_inputs.iter().map(|input| {
            input
                .as_ref()
                .expect("planned descriptor is present")
                .kind()
        }));
        // Fitting replacements consume the existing typed-record reserve.
        // Capacity growth or exhausted record bytes replenish vacant slots.
        let reserve = source
            .remaining_record_reserve_after(&record_kinds[source.descriptor.cold_len..])
            .map_err(map_fragment_relocation_rejection)?;
        let reserve = if descriptor.young_capacity > source.descriptor.young_capacity
            || descriptor.cold_capacity > source.descriptor.cold_capacity
            || (reserve == 0 && cold_len > source.descriptor.cold_len)
        {
            B5LayoutPlan::resident_record_reserve(descriptor, reserve)
                .map_err(map_fragment_build_rejection)?
        } else {
            reserve
        };
        let layout = B5LayoutPlan::prepare_descriptor_with_record_reserve(
            Some(descriptor),
            &record_kinds,
            reserve,
        )
        .map_err(map_fragment_build_rejection)?;
        let faults = copy_faults.relocation();
        let (mut draft, direct) = begin_stopped_replacement(
            Some(lease),
            &source,
            Some(descriptor),
            layout,
            &faults,
            None,
            Some((
                core::slice::from_ref(fragment),
                core::slice::from_ref(&plan),
            )),
        )
        .map_err(map_fragment_relocation_rejection)?;
        draft.new_object_placement = new_placement;
        let mut work = B5RelocationWork::default();
        initialize_relocated_direct_space(
            &mut draft,
            &source,
            &direct,
            DirectSpace::Young,
            descriptor.young_capacity,
            &faults,
            &mut work,
            DirectRelocationTail::AppendAtLiveEnd,
        )
        .map_err(map_fragment_relocation_rejection)?;
        initialize_relocated_direct_space(
            &mut draft,
            &source,
            &direct,
            DirectSpace::Old,
            descriptor.old_capacity,
            &faults,
            &mut work,
            DirectRelocationTail::PreserveCapacity,
        )
        .map_err(map_fragment_relocation_rejection)?;
        let existing_roots = rewrite_stopped_roots(
            existing_roots,
            &source,
            draft.base(),
            &direct,
            &faults,
            &mut work,
        )
        .map_err(map_fragment_relocation_rejection)?;
        initialize_relocated_descriptors(&mut draft, &source, &direct, None, &faults, &mut work)
            .map_err(map_fragment_relocation_rejection)?;
        let mut plan = plan;
        initialize_fragment_copy(
            &mut draft,
            &source,
            &direct,
            fragment,
            &mut plan,
            descriptor.young_capacity,
            descriptor.young_len,
            copy_faults,
        )?;

        let exported_roots = fragment_copy_roots(&plan, &draft, &direct, copy_faults)?;
        draft
            .validate_before_publication(Some(descriptor))
            .map_err(|_| FragmentHeapCopyRejection::Destination)?;
        let candidate = draft.publish();
        let candidate_source =
            LiveB5Source::open(&candidate).map_err(map_fragment_relocation_rejection)?;
        candidate
            .publication_marker()
            .map_err(|_| FragmentHeapCopyRejection::Destination)?
            .validate_stopped_replacement_destination(destination_stamp, lease)
            .map_err(|rejection| {
                FragmentHeapCopyRejection::Admission(FragmentHeapCopyAdmissionRejection::Binding(
                    rejection,
                ))
            })?;
        let reachability = trace_b5_reachability_charging_descriptor_suffix(
            &candidate_source,
            &exported_roots,
            source.descriptor.cold_len,
        )
        .map_err(map_fragment_import_scan_rejection)?;
        for object in plan.objects() {
            if object.reused.is_some() {
                continue;
            }
            match object.placement {
                FragmentCopyPlacement::Direct { index, .. }
                    if reachability.object_marks(DirectSpace::Young)[index] == 0 =>
                {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
                FragmentCopyPlacement::Cold { zero_based_slot }
                    if reachability.descriptors[zero_based_slot] == 0 =>
                {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
                _ => {}
            }
            if let Some(slot) = object.binary_lease_slot
                && reachability.descriptors.get(slot).copied() != Some(1)
            {
                return Err(FragmentHeapCopyRejection::InvalidReference);
            }
        }
        if reachability.binary_vheap.old_words != 0 || reachability.binary_vheap.old_leases != 0 {
            return Err(FragmentHeapCopyRejection::Destination);
        }
        let replacement_young_binary_words = binary_vheap_base
            .young_binary_words
            .checked_add(reachability.binary_vheap.young_words)
            .ok_or(FragmentHeapCopyRejection::YoungBinaryVHeapAccountingOverflow)?;
        let replacement_old_binary_words = binary_vheap_base.old_binary_words;
        copy_faults.check(FragmentHeapCopyFaultPoint::AfterCandidateValidation)?;
        Ok(PreparedFragmentCopy::Replacement(
            PreparedFragmentHeapCopy {
                imported_allocation_words: plan.imported_allocation_words,
                candidate,
                existing_roots,
                exported_roots,
                imported_binary_vheap: reachability.binary_vheap,
                replacement_young_binary_words,
                replacement_old_binary_words,
                retirement: source.retirement_plan(),
                placement: new_placement,
            },
        ))
    }

    fn is_direct_fragment_graph(plan: &FragmentCopyPlan) -> bool {
        plan.descriptor_inputs.is_empty()
            && plan.binary_inputs.iter().all(Option::is_none)
            && plan.direct_starts.len() == plan.direct_words
            && plan.objects().iter().all(|object| {
                object.reused.is_some()
                    || (object.binary_lease_slot.is_none()
                        && matches!(
                            (object.root.shape(), object.placement),
                            (
                                FragmentObjectShape::Tuple,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Boxed,
                                    ..
                                }
                            ) | (
                                FragmentObjectShape::Cons,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Cons,
                                    ..
                                }
                            )
                        ))
            })
    }

    fn is_identity_fragment_graph(plan: &FragmentCopyPlan) -> bool {
        plan.descriptor_inputs.iter().all(|input| {
            matches!(
                input,
                Some(PreparedFragmentDescriptor::Resident(
                    ResidentDescriptorInput::Pid(_) | ResidentDescriptorInput::Ref(_)
                ))
            )
        }) && plan.binary_inputs.iter().all(Option::is_none)
            && plan.direct_starts.len() == plan.direct_words
            && plan.objects().iter().all(|object| {
                object.reused.is_some()
                    || (object.binary_lease_slot.is_none()
                        && matches!(
                            (object.root.shape(), object.placement),
                            (
                                FragmentObjectShape::Tuple,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Boxed,
                                    ..
                                }
                            ) | (
                                FragmentObjectShape::Cons,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Cons,
                                    ..
                                }
                            ) | (
                                FragmentObjectShape::Pid | FragmentObjectShape::Ref,
                                FragmentCopyPlacement::Cold { .. }
                            )
                        ))
            })
    }

    fn is_fused_term_build_fragment_graph(plan: &FragmentCopyPlan) -> bool {
        plan.descriptor_inputs.iter().all(|input| {
            matches!(
                input,
                Some(PreparedFragmentDescriptor::FlatMap(_))
                    | Some(PreparedFragmentDescriptor::Resident(
                        ResidentDescriptorInput::Pid(_) | ResidentDescriptorInput::Ref(_)
                    ))
            )
        }) && plan.binary_inputs.iter().all(Option::is_none)
            && plan.direct_starts.len() == plan.direct_words
            && plan.objects().iter().all(|object| {
                object.reused.is_some()
                    || (object.binary_lease_slot.is_none()
                        && matches!(
                            (object.root.shape(), object.placement),
                            (
                                FragmentObjectShape::Tuple,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Boxed,
                                    ..
                                }
                            ) | (
                                FragmentObjectShape::Cons,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Cons,
                                    ..
                                }
                            ) | (
                                FragmentObjectShape::FlatMap,
                                FragmentCopyPlacement::Cold { .. }
                            ) | (
                                FragmentObjectShape::Pid | FragmentObjectShape::Ref,
                                FragmentCopyPlacement::Cold { .. }
                            )
                        ))
            })
    }

    #[allow(
        clippy::type_complexity,
        reason = "one checked tail retains packed starts and exported words until the sole writer commits"
    )]
    pub(super) fn prepare_direct_fragment_tail(
        source: &LiveB5Source<'_>,
        fragments: &[FragmentHeapCopySource],
        plans: &[FragmentCopyPlan],
        next_direct: usize,
        output_root_count: usize,
        copy_faults: &FragmentHeapCopyFaultSelector,
    ) -> Result<
        (
            PreparedTermBuildTail<'static>,
            Box<[DirectStartShape]>,
            Box<[ExecutionWord]>,
        ),
        FragmentHeapCopyRejection,
    > {
        if !source
            .young_range_is_vacant(source.descriptor.young_len, next_direct)
            .map_err(map_fragment_relocation_rejection)?
        {
            return Err(FragmentHeapCopyRejection::Destination);
        }
        let mut exported_roots = Vec::new();
        exported_roots
            .try_reserve_exact(output_root_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let added_words = next_direct
            .checked_sub(source.descriptor.young_len)
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        let mut words = BuildVec::new_in(capture_allocator());
        words
            .try_reserve_exact(added_words)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut starts = Vec::new();
        starts
            .try_reserve_exact(added_words)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        for (fragment, plan) in fragments.iter().zip(plans) {
            let plan_start = words.len();
            for (object_ordinal, object) in plan.objects().iter().enumerate() {
                if object.reused.is_some() {
                    continue;
                }
                if matches!(object.placement, FragmentCopyPlacement::Cold { .. }) {
                    if !matches!(
                        object.root.shape(),
                        FragmentObjectShape::FlatMap
                            | FragmentObjectShape::HamtMap
                            | FragmentObjectShape::Fun
                            | FragmentObjectShape::Pid
                            | FragmentObjectShape::Ref
                    ) {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                    continue;
                }
                let FragmentCopyPlacement::Direct { index, kind } = object.placement else {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                };
                let expected_index = source
                    .descriptor
                    .young_len
                    .checked_add(words.len())
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                if index != expected_index {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
                if matches!(
                    object.root.shape(),
                    FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
                ) {
                    let Some(Some(fragment_copy::PreparedFragmentBinary::Inline {
                        kind: binary_kind,
                        bit_len,
                        data,
                    })) = plan.binary_inputs.get(object_ordinal)
                    else {
                        return Err(FragmentHeapCopyRejection::InvalidBinary);
                    };
                    if kind != DirectKind::Boxed
                        || object.binary_lease_slot.is_some()
                        || object.initializes_binary_lease
                        || !matches!(
                            (object.root.shape(), *binary_kind),
                            (FragmentObjectShape::Binary, ObjectKind::Binary)
                                | (FragmentObjectShape::BitBinary, ObjectKind::BitBinary)
                        )
                    {
                        return Err(FragmentHeapCopyRejection::InvalidBinary);
                    }
                    let first_plan_word = source
                        .descriptor
                        .young_len
                        .checked_add(plan_start)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    let local_start = index
                        .checked_sub(first_plan_word)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    let width = 3usize
                        .checked_add(data.len())
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    let local_end = local_start
                        .checked_add(width)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    let object_starts = plan
                        .direct_starts
                        .get(local_start..local_end)
                        .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                    if object_starts.first() != Some(&DirectStartShape::Boxed)
                        || object_starts[1..]
                            .iter()
                            .any(|shape| *shape != DirectStartShape::Interior)
                    {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                    let payload_words = width
                        .checked_sub(1)
                        .and_then(|n| u64::try_from(n).ok())
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    let metadata = [
                        ObjectStorageWord::header(*binary_kind, payload_words)
                            .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                        ObjectStorageWord::from_raw(BINARY_WINDOW_INLINE),
                        ObjectStorageWord::from_raw(*bit_len),
                    ];
                    for word in metadata
                        .into_iter()
                        .chain(data.iter().copied().map(ObjectStorageWord::from_raw))
                    {
                        words.push(word);
                        copy_faults
                            .check(FragmentHeapCopyFaultPoint::AfterImportedWord(words.len()))?;
                    }
                    continue;
                }
                let fields = fragment
                    .storage()
                    .object_fields(object.root)
                    .map_err(FragmentHeapCopyRejection::Projection)?;
                let start = match kind {
                    DirectKind::Boxed => {
                        let arity = u64::try_from(fields.len())
                            .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
                        words.push(
                            ObjectStorageWord::header(ObjectKind::Tuple, arity)
                                .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                        );
                        copy_faults
                            .check(FragmentHeapCopyFaultPoint::AfterImportedWord(words.len()))?;
                        DirectStartShape::Boxed
                    }
                    DirectKind::Cons if fields.len() == 2 => DirectStartShape::Cons,
                    _ => return Err(FragmentHeapCopyRejection::InvalidReference),
                };
                let first_plan_word = source
                    .descriptor
                    .young_len
                    .checked_add(plan_start)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                let local_start = index
                    .checked_sub(first_plan_word)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                let width = fields
                    .len()
                    .checked_add(usize::from(kind == DirectKind::Boxed))
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                let local_end = local_start
                    .checked_add(width)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                let object_starts = plan
                    .direct_starts
                    .get(local_start..local_end)
                    .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                if object_starts.first() != Some(&start)
                    || object_starts[1..]
                        .iter()
                        .any(|shape| *shape != DirectStartShape::Interior)
                {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
                for (field_index, field) in fields.iter().copied().enumerate() {
                    words.push(ObjectStorageWord::execution(fragment_message_field_word(
                        fragment,
                        plan,
                        object_ordinal,
                        field_index,
                        field,
                        source.base,
                        &source.direct,
                    )?));
                    copy_faults
                        .check(FragmentHeapCopyFaultPoint::AfterImportedWord(words.len()))?;
                }
            }
            if words.len().checked_sub(plan_start) != Some(plan.direct_words) {
                return Err(FragmentHeapCopyRejection::InvalidReference);
            }
            starts.extend_from_slice(&plan.direct_starts);
            for index in plan.exported() {
                let object = plan
                    .objects()
                    .get(*index)
                    .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                exported_roots.push(fragment_object_word(object, source.base, &source.direct)?);
                copy_faults.check(FragmentHeapCopyFaultPoint::AfterExportedRoot(
                    exported_roots.len(),
                ))?;
            }
        }
        if words.len() != added_words || starts.len() != added_words {
            return Err(FragmentHeapCopyRejection::InvalidReference);
        }
        // The exact appended range was verified before staging. Check all
        // initialized start-byte fault ordinals before the live writer,
        // matching replacement preparation chronology.
        let first_imported_byte = source.descriptor.young_len / STARTS_PER_BYTE;
        let imported_end_byte =
            packed_start_bytes(next_direct).map_err(map_fragment_build_rejection)?;
        for byte in first_imported_byte..imported_end_byte {
            copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedStartByte(
                byte - first_imported_byte + 1,
            ))?;
        }
        let starts = finish_exact_box(starts, added_words)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let exported_roots = finish_exact_box(exported_roots, output_root_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        copy_faults.check(FragmentHeapCopyFaultPoint::AfterCandidateValidation)?;
        Ok((
            PreparedTermBuildTail {
                placement: HeapObjectPlacement::Heap,
                base: source.base,
                allocation: source.allocation,
                direct: source.direct,
                descriptor: source.descriptor,
                young_end: next_direct,
                cold_end: source.descriptor.cold_len,
                words,
                starts: PreparedTermTailStarts::Borrowed(&[]),
                records: BuildVec::new_in(capture_allocator()),
            },
            starts,
            exported_roots,
        ))
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the atomic multi-source plan keeps destination, roots, policy, output, and fault evidence explicit"
    )]
    fn prepare_multi_fragment_heap_copy(
        &self,
        lease: &SchedulerTermLease,
        destination_stamp: &FragmentHeapCopyDestination,
        existing_roots: &[ExecutionWord],
        fragments: &mut Vec<FragmentHeapCopySource>,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        output_plan: &mut MultiFragmentOutputPlan,
        copy_faults: &FragmentHeapCopyFaultSelector,
        import_faults: &OwnedTermImportBatchFaultSelector,
    ) -> Result<(PreparedFragmentCopy, Box<[usize]>), FragmentHeapCopyRejection> {
        copy_faults.check(FragmentHeapCopyFaultPoint::BeforePlanning)?;
        if fragments.is_empty()
            && matches!(
                output_plan,
                MultiFragmentOutputPlan::ExportSelectedRoots { .. }
            )
        {
            return Err(FragmentHeapCopyRejection::InvalidRoot);
        }
        if let MultiFragmentOutputPlan::PersistentMapSnapshot(plan) = output_plan
            && plan.accumulator_root_ordinal >= existing_roots.len()
        {
            return Err(FragmentHeapCopyRejection::InvalidRoot);
        }
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(map_fragment_relocation_rejection)?;
        if let MultiFragmentOutputPlan::ImportedTermBuild { plan, .. } = output_plan {
            retain_term_build_identities(&source, lease, &mut plan.nodes)
                .map_err(map_term_build_fragment_rejection)?;
        }
        for word in existing_roots.iter().copied() {
            match word
                .decode()
                .map_err(|_| FragmentHeapCopyRejection::Destination)?
            {
                DecodedExecutionWord::Direct(reference) => {
                    source
                        .direct_coordinate(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| FragmentHeapCopyRejection::Destination)?;
                }
                DecodedExecutionWord::External(reference) => source
                    .validate_external(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| FragmentHeapCopyRejection::Destination)?,
                DecodedExecutionWord::Small(_)
                | DecodedExecutionWord::Atom(_)
                | DecodedExecutionWord::Nil
                | DecodedExecutionWord::NonValue => {}
            }
        }
        let original_source_count = fragments.len();
        let source_count = original_source_count;
        let mut imported_allocation_words = 0usize;
        let mut plans = Vec::new();
        plans
            .try_reserve_exact(source_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_capacity(&plans, source_count) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        let mut root_counts = Vec::new();
        root_counts
            .try_reserve_exact(source_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_capacity(&root_counts, source_count) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        let mut next_direct = source.descriptor.young_len;
        let mut next_descriptor = source.descriptor.cold_len;
        let mut exported_root_count = 0usize;
        let incoming_message_copy = match output_plan {
            MultiFragmentOutputPlan::ExportSelectedRoots {
                incoming_message_copy,
                ..
            } => *incoming_message_copy,
            MultiFragmentOutputPlan::ImportedTermBuild { plan, .. }
                if plan.message_purpose.is_message() =>
            {
                Some(IncomingOwnedMessageCopy {
                    allocation: plan.message_purpose.allocation(),
                    payload: None,
                })
            }
            _ => None,
        };
        let mut message_copy_complete = true;
        let mut source_index = 0;
        while source_index < fragments.len() {
            plans
                .try_reserve(1)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            root_counts
                .try_reserve(1)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            let fragment = &fragments[source_index];
            let persistent_value = fragment.persistent_value_source().map(Arc::clone);
            let mut plan = FragmentCopyPlan::prepare_qualified(
                fragment,
                next_direct,
                next_descriptor,
                copy_faults,
                &source,
                &lease.vm_identity_domain(),
                fragment.module_literal_hamt_states().is_some(),
                Some((&fragments[..source_index], &plans)),
            )?;
            if let Some(message) = incoming_message_copy {
                let payload_root = message
                    .payload
                    .and_then(|(source, root)| (source == source_index).then_some(root));
                let expanded = plan.expand_direct_message_occurrences(
                    fragment,
                    next_direct,
                    next_descriptor,
                    payload_root,
                )?;
                message_copy_complete &= expanded;
                if expanded {
                    plan.prepare_copied_map_records(next_descriptor, |store, slot| {
                        self.prepare_copied_map_records(
                            lease,
                            destination_stamp,
                            store,
                            slot,
                            fragments,
                            None,
                        )
                    })?;
                }
            } else if let Some(value) = persistent_value {
                plan.prepare_copied_map_records(next_descriptor, |store, slot| {
                    self.prepare_copied_map_records(
                        lease,
                        destination_stamp,
                        store,
                        slot,
                        fragments,
                        Some(&value),
                    )
                })?;
            }
            imported_allocation_words = imported_allocation_words
                .checked_add(plan.imported_allocation_words)
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            let root_count = if source_index < original_source_count {
                plan.exported().len()
            } else {
                0
            };
            exported_root_count = exported_root_count
                .checked_add(root_count)
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            next_direct = next_direct
                .checked_add(plan.direct_words)
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            next_descriptor = next_descriptor
                .checked_add(plan.descriptor_inputs.len())
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            root_counts.push(root_count);
            plans.push(plan);
            import_faults.check(OwnedTermImportBatchFaultPoint::AfterSourcePlan(
                source_index
                    .checked_add(1)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
            ))?;
            source_index += 1;
        }
        // Map children use later sources of this same transaction. Resolve
        // their exact object placements while every original export is still
        // present, then remove only auxiliary caller outputs. Both writers
        // retain the same child bindings and actual copied objects.
        for index in 0..plans.len() {
            let (before, after) = plans.split_at_mut(index + 1);
            before[index].bind_copied_map_fields(|source, root| {
                let plan = source
                    .checked_sub(index + 1)
                    .and_then(|source| after.get(source))
                    .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                let object = plan
                    .exported()
                    .get(root)
                    .and_then(|index| plan.objects().get(*index))
                    .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                Ok((object.placement, object.reused))
            })?;
        }
        for plan in &mut plans[original_source_count..] {
            plan.retain_only_auxiliary_objects();
        }
        let source_count = fragments.len();
        if root_counts.capacity() != source_count {
            let mut exact = Vec::new();
            exact
                .try_reserve_exact(source_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            exact.extend(root_counts);
            root_counts = exact;
        }
        if let MultiFragmentOutputPlan::ExportSelectedRoots { expected, .. } = output_plan
            && exported_root_count != *expected
        {
            return Err(FragmentHeapCopyRejection::ExportedRootCountMismatch {
                expected: *expected,
                observed: exported_root_count,
            });
        }
        copy_faults.check(FragmentHeapCopyFaultPoint::AfterPlanning)?;
        let (additional_direct_words, additional_descriptors) = match output_plan {
            MultiFragmentOutputPlan::ExportSelectedRoots { .. } => (0, 0),
            MultiFragmentOutputPlan::ImportedTermBuild { plan, .. } => {
                (plan.direct_words, plan.cold_descriptors)
            }
            MultiFragmentOutputPlan::PersistentMapSnapshot(plan) => {
                (plan.direct_words(), plan.nested_stores.len())
            }
            MultiFragmentOutputPlan::GetMapElements(plan) => (0, plan.nested_stores.len()),
        };
        next_direct = next_direct
            .checked_add(additional_direct_words)
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        next_descriptor = next_descriptor
            .checked_add(additional_descriptors)
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        if next_descriptor > MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize {
            return Err(FragmentHeapCopyRejection::Capacity);
        }
        let young_capacity = if matches!(
            output_plan,
            MultiFragmentOutputPlan::PersistentMapSnapshot(PersistentMapSnapshotBuildPlan {
                role: PersistentMapSnapshotBuildRole::Root(PersistentMapPairBuildRoot::Inline(_)),
                ..
            })
        ) {
            // One complete replacement pays for an amortized run of inline
            // snapshot cons cells. Growth remains bounded by the existing
            // process direct-word limit; an unrepresentable reserve falls
            // back to the exact live extent.
            next_direct
                .checked_next_power_of_two()
                .filter(|capacity| {
                    u64::try_from(*capacity).is_ok_and(|n| n <= MAX_PROCESS_HEAP_WORDS)
                })
                .unwrap_or(next_direct)
                .max(source.descriptor.young_capacity)
        } else if next_direct > source.descriptor.young_capacity {
            Self::term_build_growth_capacity(
                source.descriptor,
                next_direct - source.descriptor.young_len,
            )
            .map_err(|_| FragmentHeapCopyRejection::Capacity)?
        } else {
            source.descriptor.young_capacity
        };
        // An absent on-heap fit belongs to the original off-heap Message.
        // Ordinary copies have no Message purpose at all.
        let new_placement = match incoming_message_copy {
            None => HeapObjectPlacement::Heap,
            Some(message) => {
                message
                    .allocation
                    .map_or(HeapObjectPlacement::Fragment, |allocation| {
                        let imported = message_copy_complete
                            .then(|| {
                                plans.iter().try_fold(0_usize, |words, plan| {
                                    words.checked_add(plan.direct_message_copy_words()?)
                                })
                            })
                            .flatten();
                        let complete = match output_plan {
                            MultiFragmentOutputPlan::ImportedTermBuild { plan, .. } => imported
                                .and_then(|words| {
                                    words.checked_add(plan.direct_message_copy_words()?)
                                }),
                            MultiFragmentOutputPlan::ExportSelectedRoots { .. } => imported,
                            _ => None,
                        };
                        allocation.placement(complete)
                    })
            }
        };
        let descriptor = CanonicalDescriptor {
            young_len: next_direct,
            young_fragment_words: source
                .descriptor
                .young_fragment_words
                .checked_add(if new_placement == HeapObjectPlacement::Fragment {
                    next_direct - source.descriptor.young_len
                } else {
                    0
                })
                .ok_or(FragmentHeapCopyRejection::Capacity)?,
            young_survivor_words: source.descriptor.young_survivor_words,
            young_capacity,
            old_len: source.descriptor.old_len,
            old_capacity: source.descriptor.old_capacity,
            cold_len: next_descriptor,
            cold_capacity: Self::term_build_cold_capacity(source.descriptor, next_descriptor)
                .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
        };
        validate_canonical_descriptor_for_build(descriptor)
            .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
        // Imported roles stay unpublished until this single canonical tail
        // commit. Supported generated nodes use staged coordinates and do not
        // semantically project an uninstalled imported object.
        let imported_append_allowed = incoming_message_copy.is_none() && {
            #[cfg(test)]
            {
                import_faults.selected.is_none()
            }
            #[cfg(not(test))]
            {
                true
            }
        };
        if imported_append_allowed
            && let MultiFragmentOutputPlan::ImportedTermBuild { roles, plan } = output_plan
            && plan.cohort_outputs.is_none()
            && plan.active_writable_alias.is_none()
            && plan.nodes.iter().all(|node| {
                matches!(
                    node,
                    TermBuildNode::Tuple { .. }
                        | TermBuildNode::Cons { .. }
                        | TermBuildNode::FlatMap { .. }
                        | TermBuildNode::Pid { .. }
                        | TermBuildNode::Resource { .. }
                )
            })
            && next_direct <= source.descriptor.young_capacity
            && next_descriptor <= source.descriptor.cold_capacity
            && plans.iter().all(Self::is_fused_term_build_fragment_graph)
            && let Some(record_plans) = Self::prepare_fragment_tail_record_layout(
                &source,
                &plans,
                next_descriptor
                    .checked_sub(plan.cold_descriptors)
                    .and_then(|end| end.checked_sub(source.descriptor.cold_len))
                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
            )?
        {
            import_faults.check(OwnedTermImportBatchFaultPoint::AfterCumulativeLayout)?;
            let literal_origins =
                source.prepare_nonmoving_literal_origins(lease, fragments, &plans)?;
            let fragment_direct_end = next_direct
                .checked_sub(plan.direct_words)
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            let fragment_descriptor_end = next_descriptor
                .checked_sub(plan.cold_descriptors)
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            let mut imported_roots = Vec::new();
            imported_roots
                .try_reserve_exact(roles.len())
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            for role in roles.iter() {
                let word = match role {
                    PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::Small(value)) => {
                        ExecutionWord::small(*value)
                            .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
                    }
                    PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::Atom(atom)) => {
                        ExecutionWord::atom(atom.index())
                            .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
                    }
                    PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::Nil) => {
                        ExecutionWord::nil()
                    }
                    PreparedImportedTermBuildRole::SharedRoot {
                        source: ordinal,
                        root,
                    } => {
                        let imported = plans
                            .get(*ordinal)
                            .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                        let object = imported
                            .exported()
                            .get(*root)
                            .and_then(|index| imported.objects().get(*index))
                            .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                        fragment_object_word(object, source.base, &source.direct)?
                    }
                };
                imported_roots.push(word);
            }
            if let Some(stage) = Self::prepare_term_tail_in_source(
                lease,
                existing_roots,
                plan,
                binary_vheap_base,
                &source,
                None,
                Some((
                    &imported_roots,
                    fragment_direct_end,
                    fragment_descriptor_end,
                    record_plans.as_slice(),
                )),
            )
            .map_err(map_term_build_fragment_rejection)?
            {
                let generated_records = stage.records;
                let records = Self::prepare_fragment_tail_records(
                    &source,
                    fragments,
                    &mut plans,
                    &record_plans,
                    copy_faults,
                )?;
                let mut records = records;
                records
                    .try_reserve_exact(generated_records.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                records.extend(generated_records);
                let (mut tail, starts, _imported_exports) = Self::prepare_direct_fragment_tail(
                    &source,
                    fragments,
                    &plans,
                    fragment_direct_end,
                    exported_root_count,
                    copy_faults,
                )?;
                tail.words
                    .try_reserve_exact(stage.words.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                tail.words.extend(stage.words);
                let mut starts = starts.into_vec();
                starts
                    .try_reserve_exact(plan.direct_starts.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                starts.extend_from_slice(&plan.direct_starts);
                let starts = finish_exact_box(starts, next_direct - source.descriptor.young_len)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                tail.young_end = next_direct;
                tail.cold_end = next_descriptor;
                tail.records = records;
                let mut outputs = Vec::new();
                outputs
                    .try_reserve_exact(1)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                outputs.push(stage.exported_root);
                let outputs = finish_exact_box(outputs, 1)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                let source_root_counts = finish_exact_box(root_counts, source_count)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                return Ok((
                    PreparedFragmentCopy::DirectGraphAppend(PreparedDirectFragmentAppend {
                        literal_origins,
                        tail,
                        starts,
                        exported_roots: outputs,
                        binary_vheap_base,
                        imported_allocation_words,
                    }),
                    source_root_counts,
                ));
            }
        }
        // The same admitted descriptor-free graph uses the sole nonmoving
        // writer. Its original placement is published with starts and extent;
        // semantic Fragment placement does not require physical relocation.
        if matches!(
            output_plan,
            MultiFragmentOutputPlan::ExportSelectedRoots { .. }
        ) && next_direct <= source.descriptor.young_capacity
            && next_descriptor == source.descriptor.cold_len
            && plans.iter().all(Self::is_direct_fragment_graph)
        {
            import_faults.check(OwnedTermImportBatchFaultPoint::AfterCumulativeLayout)?;
            let (mut tail, starts, exported_roots) = Self::prepare_direct_fragment_tail(
                &source,
                fragments,
                &plans,
                next_direct,
                exported_root_count,
                copy_faults,
            )?;
            tail.placement = new_placement;
            let source_root_counts = finish_exact_box(root_counts, source_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            return Ok((
                PreparedFragmentCopy::DirectGraphAppend(PreparedDirectFragmentAppend {
                    imported_allocation_words,
                    literal_origins: source
                        .prepare_nonmoving_literal_origins(lease, fragments, &plans)?,
                    tail,
                    starts,
                    exported_roots,
                    binary_vheap_base,
                }),
                source_root_counts,
            ));
        }

        if incoming_message_copy.is_none()
            && matches!(
                output_plan,
                MultiFragmentOutputPlan::ExportSelectedRoots { .. }
            )
            && next_direct <= source.descriptor.young_capacity
            && next_descriptor <= source.descriptor.cold_capacity
            && plans.iter().all(Self::is_identity_fragment_graph)
            && let Some(record_plans) = Self::prepare_fragment_tail_record_layout(
                &source,
                &plans,
                next_descriptor - source.descriptor.cold_len,
            )?
        {
            import_faults.check(OwnedTermImportBatchFaultPoint::AfterCumulativeLayout)?;
            let literal_origins =
                source.prepare_nonmoving_literal_origins(lease, fragments, &plans)?;
            let records = Self::prepare_fragment_tail_records(
                &source,
                fragments,
                &mut plans,
                &record_plans,
                copy_faults,
            )?;
            let (mut tail, starts, exported_roots) = Self::prepare_direct_fragment_tail(
                &source,
                fragments,
                &plans,
                next_direct,
                exported_root_count,
                copy_faults,
            )?;
            tail.records = records;
            tail.cold_end = next_descriptor;
            let source_root_counts = finish_exact_box(root_counts, source_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            return Ok((
                PreparedFragmentCopy::DirectGraphAppend(PreparedDirectFragmentAppend {
                    imported_allocation_words,
                    literal_origins,
                    tail,
                    starts,
                    exported_roots,
                    binary_vheap_base,
                }),
                source_root_counts,
            ));
        }

        drop(source);
        let source = LiveB5Source::open(self).map_err(map_fragment_relocation_rejection)?;
        if !source
            .young_range_is_vacant(
                source.descriptor.young_len,
                source.descriptor.young_capacity,
            )
            .map_err(map_fragment_relocation_rejection)?
        {
            return Err(FragmentHeapCopyRejection::Destination);
        }
        let mut record_kinds = Vec::new();
        record_kinds
            .try_reserve_exact(descriptor.cold_len)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_capacity(&record_kinds, descriptor.cold_len) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        record_kinds.extend(source.record_kinds());
        for plan in &plans {
            record_kinds.extend(plan.descriptor_inputs.iter().map(|input| {
                input
                    .as_ref()
                    .expect("planned descriptor is present")
                    .kind()
            }));
        }
        match output_plan {
            MultiFragmentOutputPlan::ExportSelectedRoots { .. } => {}
            MultiFragmentOutputPlan::ImportedTermBuild { plan, .. } => {
                for node in &plan.nodes {
                    match node {
                        TermBuildNode::Ref { .. } => {
                            record_kinds.push(DescriptorRecordKind::ResidentRef);
                        }
                        TermBuildNode::MagicRef { descriptor } => {
                            if descriptor.is_none() {
                                return Err(FragmentHeapCopyRejection::Destination);
                            }
                            record_kinds.push(DescriptorRecordKind::ResidentMagicRef);
                        }
                        TermBuildNode::Port { .. } => {
                            record_kinds.push(DescriptorRecordKind::ResidentPort);
                        }
                        TermBuildNode::Resource { descriptor } => {
                            if descriptor.is_none() {
                                return Err(FragmentHeapCopyRejection::Destination);
                            }
                            record_kinds.push(DescriptorRecordKind::ResidentResource);
                        }
                        TermBuildNode::Pid { .. } => {
                            record_kinds.push(DescriptorRecordKind::ResidentPid);
                        }
                        TermBuildNode::Fun { .. } => {
                            record_kinds.push(DescriptorRecordKind::ResidentFun);
                        }
                        TermBuildNode::BigInt { .. } => {
                            record_kinds.push(DescriptorRecordKind::ResidentBigInt);
                        }
                        TermBuildNode::Float { .. } => {
                            record_kinds.push(DescriptorRecordKind::ResidentFloat);
                        }
                        TermBuildNode::FlatMap { .. } => {
                            record_kinds.push(DescriptorRecordKind::ResidentFlatMap);
                        }
                        TermBuildNode::NativeRecord { .. }
                        | TermBuildNode::NativeRecordUpdate { .. } => {
                            record_kinds.push(DescriptorRecordKind::ResidentNativeRecord);
                        }
                        TermBuildNode::MatchContext { .. } => {
                            record_kinds.push(DescriptorRecordKind::ResidentMatchContext);
                        }
                        TermBuildNode::Binary { payload, .. } => {
                            let payload = payload
                                .as_ref()
                                .ok_or(FragmentHeapCopyRejection::Destination)?;
                            if payload.is_leased() {
                                record_kinds.push(DescriptorRecordKind::ResidentBinaryLease);
                            }
                        }
                        TermBuildNode::Cons { .. }
                        | TermBuildNode::Tuple { .. }
                        | TermBuildNode::TupleUpdate { .. }
                        | TermBuildNode::BinaryView { .. } => {}
                    }
                }
            }
            MultiFragmentOutputPlan::PersistentMapSnapshot(_) => {
                record_kinds.extend(core::iter::repeat_n(
                    DescriptorRecordKind::HamtMap,
                    additional_descriptors,
                ));
            }
            MultiFragmentOutputPlan::GetMapElements(_) => {
                record_kinds.extend(core::iter::repeat_n(
                    DescriptorRecordKind::HamtMap,
                    additional_descriptors,
                ));
            }
        }
        if record_kinds.len() != descriptor.cold_len {
            return Err(FragmentHeapCopyRejection::Destination);
        }
        // Fitting replacements consume the existing typed-record reserve.
        // Capacity growth or exhausted record bytes replenish vacant slots.
        let reserve = source
            .remaining_record_reserve_after(&record_kinds[source.descriptor.cold_len..])
            .map_err(map_fragment_relocation_rejection)?;
        let reserve = if descriptor.young_capacity > source.descriptor.young_capacity
            || descriptor.cold_capacity > source.descriptor.cold_capacity
            || (reserve == 0 && next_descriptor > source.descriptor.cold_len)
        {
            B5LayoutPlan::resident_record_reserve(descriptor, reserve)
                .map_err(map_fragment_build_rejection)?
        } else {
            reserve
        };
        let layout = B5LayoutPlan::prepare_descriptor_with_record_reserve(
            Some(descriptor),
            &record_kinds,
            reserve,
        )
        .map_err(map_fragment_build_rejection)?;
        import_faults.check(OwnedTermImportBatchFaultPoint::AfterCumulativeLayout)?;
        let output_root_count = match output_plan {
            MultiFragmentOutputPlan::ExportSelectedRoots { .. } => exported_root_count,
            MultiFragmentOutputPlan::ImportedTermBuild { .. } => 1,
            MultiFragmentOutputPlan::PersistentMapSnapshot(_) => 1,
            MultiFragmentOutputPlan::GetMapElements(plan) => plan.roots.len(),
        };
        let mut exported_roots = Vec::new();
        exported_roots
            .try_reserve_exact(output_root_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_capacity(&exported_roots, output_root_count) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        // The qualified module-literal planner above proves lineage and the
        // empty map's canonical shape. No child or lease needs relocation.
        // Preserve its prepared input until the final destination check.
        if incoming_message_copy.is_none()
            && fragments.len() == 1
            && fragments[0].module_literal_hamt_states().is_some()
            && matches!(
                output_plan,
                MultiFragmentOutputPlan::ExportSelectedRoots { .. }
            )
            && plans[0].objects().len() == 1
            && plans[0].objects()[0].root.shape() == FragmentObjectShape::HamtMap
            && plans[0].direct_words == 0
            && plans[0].direct_starts.is_empty()
            && plans[0].descriptor_inputs.len() == 1
            && plans[0].binary_inputs.iter().all(Option::is_none)
            && matches!(plans[0].descriptor_inputs[0].as_ref(),
                Some(PreparedFragmentDescriptor::FlatMap(map))
                if map.pair_count == 0 && map.source_children.is_empty()
                    && map.destination_children.is_empty()
                    && map.destination_children.capacity() == 0)
            && matches!(plans[0].objects()[0].placement,
                FragmentCopyPlacement::Cold { zero_based_slot }
                if zero_based_slot == source.descriptor.cold_len)
            && plans[0].objects()[0].binary_lease_slot.is_none()
            && plans[0].exported().iter().all(|index| *index == 0)
            && !plans[0].exported().is_empty()
            && descriptor.cold_len <= source.descriptor.cold_capacity
        {
            let record = layout.records[source.descriptor.cold_len];
            if record.kind != DescriptorRecordKind::ResidentFlatMap {
                return Err(FragmentHeapCopyRejection::Destination);
            }
            // The canonical prefix was validated by LiveB5Source::open.
            // Check its actual occupied extent as well as the destination
            // allocation before assigning a previously vacant record tail.
            let occupied_end = if source.descriptor.cold_len == 0 {
                source.direct.through_cold_slots.size()
            } else {
                let last = source
                    .record_pointer(source.descriptor.cold_len - 1)
                    .map_err(map_fragment_relocation_rejection)?
                    .1;
                last.offset
                    .checked_add(last.kind.layout().size())
                    .ok_or(FragmentHeapCopyRejection::Capacity)?
                    .max(source.direct.through_cold_slots.size())
            };
            if record.offset >= occupied_end
                && validate_record_extent(
                    record.offset,
                    record.kind.layout(),
                    source.allocation.size(),
                )
                .is_ok()
                && source.allocation.align() >= record.kind.layout().align()
            {
                let slot = ColdDescriptorSlot {
                    generation: DescriptorSlotGeneration::INITIAL,
                    locator: PackedDescriptorRecordLocator::new(record.kind, record.offset)
                        .map_err(map_fragment_build_rejection)?,
                    age: HeapObjectAge::Fresh,
                    placement: HeapObjectPlacement::Heap,
                };
                // Retained root loci were qualified above. The published prefix
                // is unchanged; the added object has no children or leases.
                for index in plans[0].exported() {
                    let object = &plans[0].objects()[*index];
                    exported_roots.push(fragment_object_word(object, source.base, &source.direct)?);
                    copy_faults.check(FragmentHeapCopyFaultPoint::AfterExportedRoot(
                        exported_roots.len(),
                    ))?;
                }
                let exported_roots = finish_exact_box(exported_roots, output_root_count)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                let source_root_counts = finish_exact_box(root_counts, source_count)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                let mut records = BuildVec::new_in(capture_allocator());
                records
                    .try_reserve_exact(1)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                records.push((record, None, slot));
                copy_faults.check_allocation(
                    FragmentHeapCopyFaultPoint::BeforeFlatMapDestinationChildrenBox,
                )?;
                copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedRecord(1))?;
                copy_faults.check(FragmentHeapCopyFaultPoint::PanicAfterImportedRecord(1))?;
                copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedSlot(1))?;
                copy_faults.check(FragmentHeapCopyFaultPoint::AfterCandidateValidation)?;
                let tail = PreparedTermBuildTail {
                    placement: HeapObjectPlacement::Heap,
                    base: source.base,
                    allocation: source.allocation,
                    direct: source.direct,
                    descriptor: source.descriptor,
                    young_end: source.descriptor.young_len,
                    cold_end: descriptor.cold_len,
                    words: BuildVec::new_in(capture_allocator()),
                    starts: PreparedTermTailStarts::Borrowed(&[]),
                    records,
                };
                // Only the typed payload is needed after preparation. Keep
                // it owned through final binding, without retaining the
                // planner's completed schedule and diagnostic scratch.
                let mut plan = plans.pop().expect("one qualified empty-map plan");
                let Some(PreparedFragmentDescriptor::FlatMap(map)) =
                    plan.descriptor_inputs[0].take()
                else {
                    unreachable!("the checked empty-map plan retains its typed input")
                };
                return Ok((
                    PreparedFragmentCopy::EmptyMapAppend(PreparedEmptyMapAppend {
                        literal_origins: source.prepare_nonmoving_literal_origins(
                            lease,
                            fragments,
                            core::slice::from_ref(&plan),
                        )?,
                        tail,
                        map,
                        exported_roots,
                        binary_vheap_base,
                    }),
                    source_root_counts,
                ));
            }
        }
        let faults = copy_faults.relocation();
        let (mut draft, direct) = begin_stopped_replacement(
            Some(lease),
            &source,
            Some(descriptor),
            layout,
            &faults,
            None,
            Some((fragments, &plans)),
        )
        .map_err(map_fragment_relocation_rejection)?;
        draft.new_object_placement = new_placement;
        let mut work = B5RelocationWork::default();
        initialize_relocated_direct_space(
            &mut draft,
            &source,
            &direct,
            DirectSpace::Young,
            descriptor.young_capacity,
            &faults,
            &mut work,
            DirectRelocationTail::AppendAtLiveEnd,
        )
        .map_err(map_fragment_relocation_rejection)?;
        initialize_relocated_direct_space(
            &mut draft,
            &source,
            &direct,
            DirectSpace::Old,
            descriptor.old_capacity,
            &faults,
            &mut work,
            DirectRelocationTail::PreserveCapacity,
        )
        .map_err(map_fragment_relocation_rejection)?;
        let rewritten_existing_roots = rewrite_stopped_roots(
            existing_roots,
            &source,
            draft.base(),
            &direct,
            &faults,
            &mut work,
        )
        .map_err(map_fragment_relocation_rejection)?;
        initialize_relocated_descriptors(&mut draft, &source, &direct, None, &faults, &mut work)
            .map_err(map_fragment_relocation_rejection)?;

        let mut first_direct = source.descriptor.young_len;
        let mut first_descriptor = source.descriptor.cold_len;
        for ((fragment, plan), root_count) in fragments
            .iter()
            .zip(plans.iter_mut())
            .zip(root_counts.iter().copied())
        {
            debug_assert_eq!(root_count, plan.exported().len());
            initialize_fragment_copy_objects(
                &mut draft,
                &source,
                &direct,
                fragment,
                plan,
                source.descriptor.young_len,
                first_descriptor,
                source.descriptor.cold_len,
                copy_faults,
            )?;
            first_direct = first_direct
                .checked_add(plan.direct_words)
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            first_descriptor = first_descriptor
                .checked_add(plan.descriptor_inputs.len())
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
        }
        let fragment_direct_end = first_direct;
        let fragment_descriptor_end = first_descriptor;
        let mut imported_snapshot_roots = None;
        let mut imported_source_roots = None;
        let additional_starts: &[DirectStartShape] = match output_plan {
            MultiFragmentOutputPlan::ExportSelectedRoots { .. } => &[],
            MultiFragmentOutputPlan::ImportedTermBuild { roles, plan } => {
                let mut literal_roots = Vec::new();
                literal_roots
                    .try_reserve_exact(roles.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                if !has_exact_capacity(&literal_roots, roles.len()) {
                    return Err(FragmentHeapCopyRejection::Allocation);
                }
                for role in roles.iter() {
                    let word = match role {
                        PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::Small(value)) => {
                            ExecutionWord::small(*value)
                                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)
                        }
                        PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::Atom(atom)) => {
                            ExecutionWord::atom(atom.index())
                                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)
                        }
                        PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::Nil) => {
                            Ok(ExecutionWord::nil())
                        }
                        PreparedImportedTermBuildRole::SharedRoot { source, root } => {
                            let plan = plans
                                .get(*source)
                                .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                            let object = plan
                                .exported()
                                .get(*root)
                                .and_then(|object| plan.objects().get(*object))
                                .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                            fragment_object_word(object, draft.base(), &direct)
                        }
                    }?;
                    literal_roots.push(word);
                }
                let exported_root = initialize_term_build_nodes(
                    &mut draft,
                    &source,
                    &direct,
                    plan,
                    existing_roots,
                    &literal_roots,
                    fragment_direct_end,
                    fragment_descriptor_end,
                    &faults,
                    &mut work,
                )
                .map_err(map_term_build_fragment_rejection)?;
                first_direct = first_direct
                    .checked_add(plan.direct_words)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                first_descriptor = first_descriptor
                    .checked_add(plan.cold_descriptors)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                exported_roots.push(exported_root);
                imported_source_roots = Some(literal_roots);
                &plan.direct_starts
            }
            MultiFragmentOutputPlan::PersistentMapSnapshot(plan) => {
                for (ordinal, descriptor_input) in plan.nested_stores.iter_mut().enumerate() {
                    let index = fragment_descriptor_end
                        .checked_add(ordinal)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    let record = descriptor_input
                        .take()
                        .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                    initialize_fragment_hamt_descriptor(
                        &mut draft,
                        index,
                        index
                            .checked_sub(source.descriptor.cold_len)
                            .and_then(|value| value.checked_add(1))
                            .ok_or(FragmentHeapCopyRejection::Capacity)?,
                        record,
                        copy_faults,
                    )?;
                }
                first_descriptor = first_descriptor
                    .checked_add(plan.nested_stores.len())
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;

                let accumulator = rewritten_existing_roots
                    .get(plan.accumulator_root_ordinal)
                    .copied()
                    .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                match &plan.role {
                    PersistentMapSnapshotBuildRole::Association { key, value } => {
                        let key = persistent_map_pair_build_root_word(
                            key,
                            &plans,
                            fragment_descriptor_end,
                            &draft,
                            &direct,
                        )?;
                        let value = persistent_map_pair_build_root_word(
                            value,
                            &plans,
                            fragment_descriptor_end,
                            &draft,
                            &direct,
                        )?;
                        let tuple_index = fragment_direct_end;
                        let cons_index = tuple_index
                            .checked_add(3)
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        let header = ObjectStorageWord::header(ObjectKind::Tuple, 2)
                            .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
                        let tuple_word = ExecutionWord::direct(
                            destination_direct_pointer(
                                draft.base(),
                                &direct,
                                DirectSpace::Young,
                                tuple_index,
                            )
                            .map_err(|_| FragmentHeapCopyRejection::Destination)?,
                            DirectKind::Boxed,
                        )
                        .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?;
                        let result_word = ExecutionWord::direct(
                            destination_direct_pointer(
                                draft.base(),
                                &direct,
                                DirectSpace::Young,
                                cons_index,
                            )
                            .map_err(|_| FragmentHeapCopyRejection::Destination)?,
                            DirectKind::Cons,
                        )
                        .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?;
                        for (offset, word) in [
                            header,
                            ObjectStorageWord::execution(key),
                            ObjectStorageWord::execution(value),
                            ObjectStorageWord::execution(tuple_word),
                            ObjectStorageWord::execution(accumulator),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            write_relocated_direct_word(
                                &mut draft,
                                DirectSpace::Young,
                                tuple_index
                                    .checked_add(offset)
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
                                word,
                                &RelocationFaultSelector::default(),
                            )
                            .map_err(map_fragment_relocation_rejection)?;
                            copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedWord(
                                tuple_index
                                    .checked_add(offset)
                                    .and_then(|index| {
                                        index.checked_sub(source.descriptor.young_len)
                                    })
                                    .and_then(|index| index.checked_add(1))
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
                            ))?;
                        }
                        first_direct = first_direct
                            .checked_add(5)
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        imported_snapshot_roots = Some(([key, value], 2));
                        exported_roots.push(result_word);
                        &[
                            DirectStartShape::Boxed,
                            DirectStartShape::Interior,
                            DirectStartShape::Interior,
                            DirectStartShape::Cons,
                            DirectStartShape::Interior,
                        ]
                    }
                    PersistentMapSnapshotBuildRole::Root(root) => {
                        let root = persistent_map_pair_build_root_word(
                            root,
                            &plans,
                            fragment_descriptor_end,
                            &draft,
                            &direct,
                        )?;
                        let cons_index = fragment_direct_end;
                        let result_word = ExecutionWord::direct(
                            destination_direct_pointer(
                                draft.base(),
                                &direct,
                                DirectSpace::Young,
                                cons_index,
                            )
                            .map_err(|_| FragmentHeapCopyRejection::Destination)?,
                            DirectKind::Cons,
                        )
                        .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?;
                        for (offset, word) in [
                            ObjectStorageWord::execution(root),
                            ObjectStorageWord::execution(accumulator),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            write_relocated_direct_word(
                                &mut draft,
                                DirectSpace::Young,
                                cons_index
                                    .checked_add(offset)
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
                                word,
                                &RelocationFaultSelector::default(),
                            )
                            .map_err(map_fragment_relocation_rejection)?;
                            copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedWord(
                                cons_index
                                    .checked_add(offset)
                                    .and_then(|index| {
                                        index.checked_sub(source.descriptor.young_len)
                                    })
                                    .and_then(|index| index.checked_add(1))
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
                            ))?;
                        }
                        first_direct = first_direct
                            .checked_add(2)
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        imported_snapshot_roots = Some(([root, ExecutionWord::nil()], 1));
                        exported_roots.push(result_word);
                        &[DirectStartShape::Cons, DirectStartShape::Interior]
                    }
                }
            }
            MultiFragmentOutputPlan::GetMapElements(plan) => {
                let imported_count = plan
                    .roots
                    .iter()
                    .filter(|root| matches!(root, GetMapElementsBuildRoot::Imported(_)))
                    .count();
                let mut imported_roots = Vec::new();
                imported_roots
                    .try_reserve_exact(imported_count)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                if !has_exact_capacity(&imported_roots, imported_count) {
                    return Err(FragmentHeapCopyRejection::Allocation);
                }
                for (ordinal, descriptor_input) in plan.nested_stores.iter_mut().enumerate() {
                    let index = fragment_descriptor_end
                        .checked_add(ordinal)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    let record = descriptor_input
                        .take()
                        .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                    initialize_fragment_hamt_descriptor(
                        &mut draft,
                        index,
                        index
                            .checked_sub(source.descriptor.cold_len)
                            .and_then(|value| value.checked_add(1))
                            .ok_or(FragmentHeapCopyRejection::Capacity)?,
                        record,
                        copy_faults,
                    )?;
                }
                first_descriptor = first_descriptor
                    .checked_add(plan.nested_stores.len())
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                for root in plan.roots.iter() {
                    let word = match root {
                        GetMapElementsBuildRoot::Resident { root_ordinal } => {
                            rewritten_existing_roots
                                .get(*root_ordinal)
                                .copied()
                                .ok_or(FragmentHeapCopyRejection::InvalidRoot)?
                        }
                        GetMapElementsBuildRoot::Imported(root) => {
                            persistent_map_pair_build_root_word(
                                root,
                                &plans,
                                fragment_descriptor_end,
                                &draft,
                                &direct,
                            )?
                        }
                    };
                    if matches!(root, GetMapElementsBuildRoot::Imported(_)) {
                        imported_roots.push(word);
                    }
                    exported_roots.push(word);
                }
                // Resident selections already belong to the retained base.
                // Only newly imported roots contribute binary heap charges.
                imported_source_roots = Some(imported_roots);
                &[]
            }
        };
        debug_assert_eq!(first_direct, descriptor.young_len);
        debug_assert_eq!(first_descriptor, descriptor.cold_len);
        for index in draft.young_words_initialized..descriptor.young_capacity {
            write_relocated_direct_word(
                &mut draft,
                DirectSpace::Young,
                index,
                ObjectStorageWord::uninitialized(),
                &RelocationFaultSelector::default(),
            )
            .map_err(map_fragment_relocation_rejection)?;
        }
        initialize_multi_fragment_starts(
            &mut draft,
            &source,
            &plans,
            additional_starts,
            descriptor.young_capacity,
            descriptor.young_len,
            copy_faults,
        )?;

        if matches!(
            output_plan,
            MultiFragmentOutputPlan::ExportSelectedRoots { .. }
        ) {
            for plan in &plans {
                append_fragment_copy_roots(
                    plan,
                    &draft,
                    &direct,
                    &mut exported_roots,
                    copy_faults,
                )?;
            }
        }
        let exported_roots = finish_exact_box(exported_roots, output_root_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        draft
            .validate_before_publication(Some(descriptor))
            .map_err(|_| FragmentHeapCopyRejection::Destination)?;
        let candidate = draft.publish();
        let candidate_source =
            LiveB5Source::open(&candidate).map_err(map_fragment_relocation_rejection)?;
        candidate
            .publication_marker()
            .map_err(|_| FragmentHeapCopyRejection::Destination)?
            .validate_stopped_replacement_destination(destination_stamp, lease)
            .map_err(|rejection| {
                FragmentHeapCopyRejection::Admission(FragmentHeapCopyAdmissionRejection::Binding(
                    rejection,
                ))
            })?;
        // Existing descriptor edges keep their already-settled binary charge,
        // including literal objects whose coordinates were physically reused.
        let first_charged_descriptor = source.descriptor.cold_len;
        let reachability = trace_b5_reachability_charging_descriptor_suffix(
            &candidate_source,
            &exported_roots,
            first_charged_descriptor,
        )
        .map_err(map_fragment_import_scan_rejection)?;
        for (plan_index, plan) in plans.iter().enumerate() {
            for (object_index, object) in plan.objects().iter().enumerate() {
                if object.reused.is_some() {
                    continue;
                }
                let unreferenced = match object.placement {
                    FragmentCopyPlacement::Direct { index, .. } => {
                        reachability.object_marks(DirectSpace::Young)[index] == 0
                    }
                    FragmentCopyPlacement::Cold { zero_based_slot } => {
                        reachability.descriptors[zero_based_slot] == 0
                    }
                };
                if unreferenced && !plan.is_pruned_by_reuse(&fragments[plan_index], object_index)? {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
                if let Some(slot) = object.binary_lease_slot
                    && reachability.descriptors.get(slot).copied() != Some(1)
                {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
            }
        }
        if let MultiFragmentOutputPlan::PersistentMapSnapshot(plan) = output_plan {
            let marks = reachability.object_marks(DirectSpace::Young);
            let result_reachable = match &plan.role {
                PersistentMapSnapshotBuildRole::Association { .. } => {
                    marks.get(fragment_direct_end) == Some(&1)
                        && marks.get(
                            fragment_direct_end
                                .checked_add(3)
                                .ok_or(FragmentHeapCopyRejection::Capacity)?,
                        ) == Some(&1)
                }
                PersistentMapSnapshotBuildRole::Root(_) => {
                    marks.get(fragment_direct_end) == Some(&1)
                }
            };
            if !result_reachable {
                return Err(FragmentHeapCopyRejection::InvalidReference);
            }
            for ordinal in 0..plan.nested_stores.len() {
                let index = fragment_descriptor_end
                    .checked_add(ordinal)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                if reachability.descriptors.get(index) != Some(&1) {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
            }
        }
        if let MultiFragmentOutputPlan::GetMapElements(plan) = output_plan {
            for ordinal in 0..plan.nested_stores.len() {
                let index = fragment_descriptor_end
                    .checked_add(ordinal)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                if reachability.descriptors.get(index) != Some(&1) {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
            }
        }
        if let MultiFragmentOutputPlan::ImportedTermBuild { plan, .. } = output_plan {
            for placement in plan.node_placements.iter().copied() {
                let reachable = match placement {
                    TermBuildNodePlacement::Direct { offset, .. }
                    | TermBuildNodePlacement::Binary { offset, .. } => {
                        let index = fragment_direct_end
                            .checked_add(offset)
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        reachability.object_marks(DirectSpace::Young).get(index) == Some(&1)
                    }
                    TermBuildNodePlacement::Cold { ordinal } => {
                        let index = fragment_descriptor_end
                            .checked_add(ordinal)
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        reachability.descriptors.get(index) == Some(&1)
                    }
                };
                if !reachable {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
            }
        }
        // Selected source roots can reuse destination coordinates, including
        // an old binary lease promoted by an earlier collection. Trace their
        // entire graph, but charge only the new descriptor suffix, as the
        // enclosing-result scan above does. The retained prefix is already
        // included in binary_vheap_base and must not be charged or rejected
        // again as a newly imported old-generation lease.
        let imported_binary_vheap = match imported_snapshot_roots {
            Some((roots, len)) => {
                trace_b5_reachability_charging_descriptor_suffix(
                    &candidate_source,
                    &roots[..len],
                    first_charged_descriptor,
                )
                .map_err(map_fragment_import_scan_rejection)?
                .binary_vheap
            }
            None => match imported_source_roots.as_deref() {
                Some(roots) if !roots.is_empty() => {
                    trace_b5_reachability_charging_descriptor_suffix(
                        &candidate_source,
                        roots,
                        first_charged_descriptor,
                    )
                    .map_err(map_fragment_import_scan_rejection)?
                    .binary_vheap
                }
                Some(_) => B5BinaryVHeapScan::default(),
                None => reachability.binary_vheap,
            },
        };
        if imported_binary_vheap.old_words != 0 || imported_binary_vheap.old_leases != 0 {
            return Err(FragmentHeapCopyRejection::Destination);
        }
        let additional_binary_vheap = if matches!(
            output_plan,
            MultiFragmentOutputPlan::ImportedTermBuild { .. }
        ) {
            reachability.binary_vheap
        } else {
            imported_binary_vheap
        };
        let replacement_young_binary_words = binary_vheap_base
            .young_binary_words
            .checked_add(additional_binary_vheap.young_words)
            .ok_or(FragmentHeapCopyRejection::YoungBinaryVHeapAccountingOverflow)?;
        let replacement_old_binary_words = binary_vheap_base.old_binary_words;
        copy_faults.check(FragmentHeapCopyFaultPoint::AfterCandidateValidation)?;
        Ok((
            PreparedFragmentCopy::Replacement(PreparedFragmentHeapCopy {
                imported_allocation_words,
                candidate,
                existing_roots: rewritten_existing_roots,
                exported_roots,
                imported_binary_vheap,
                replacement_young_binary_words,
                replacement_old_binary_words,
                retirement: source.retirement_plan(),
                placement: new_placement,
            }),
            finish_exact_box(root_counts, source_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?,
        ))
    }
}
