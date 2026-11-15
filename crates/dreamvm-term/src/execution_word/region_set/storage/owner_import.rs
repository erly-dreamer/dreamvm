//! Module-literal, owned-term and record imports into a resident owner.

#![forbid(unsafe_code)]

use super::*;

fn map_store_materialization_rejection(
    rejection: crate::OwnedTermImportBatchPreparationRejection<core::convert::Infallible>,
) -> FragmentHeapCopyRejection {
    match rejection {
        crate::OwnedTermImportBatchPreparationRejection::Storage => {
            FragmentHeapCopyRejection::Allocation
        }
        _ => FragmentHeapCopyRejection::InvalidRoot,
    }
}

impl RegionSetOwner {
    /// Consume an entirely resident selection without moving its owner.
    /// Mixed selections retain their original batch for the moving installer.
    ///
    /// # Errors
    ///
    /// Retains the selection on publication, pin, domain, or allocation refusal.
    #[allow(
        clippy::type_complexity,
        reason = "nested results distinguish ready output, unchanged fallback batch, and refusal retaining the original batch"
    )]
    pub fn try_install_resident_get_map_elements_selection(
        &self,
        lease: &SchedulerTermLease,
        selection: PreparedGetMapElementsSelectionBatch,
    ) -> Result<
        Result<Box<[ExecutionWord]>, PreparedGetMapElementsSelectionBatch>,
        (
            PreparedGetMapElementsSelectionBatch,
            RegionSetPersistentMapPairFailure<core::convert::Infallible>,
        ),
    > {
        if selection
            .values
            .iter()
            .any(|value| matches!(value, PreparedGetMapElementsValueSelection::Imported(_)))
        {
            return Ok(Err(selection));
        }
        let prepare = (|| {
            let identity = self
                .root_scan_identity(lease)
                .map_err(RegionSetPersistentMapPairRejection::TermDomain)?;
            if !identity.same_publication(&selection.identity) {
                return Err(RegionSetPersistentMapPairRejection::InvalidSource);
            }
            self.validate_pinned_terms(
                &identity,
                selection.values.iter().map(|value| match value {
                    PreparedGetMapElementsValueSelection::Resident(pin) => pin,
                    PreparedGetMapElementsValueSelection::Imported(_) => {
                        unreachable!("resident selection")
                    }
                }),
            )
            .map_err(|_| RegionSetPersistentMapPairRejection::InvalidSource)?;
            let count = selection.values.len();
            let mut words = Vec::new();
            words
                .try_reserve_exact(count)
                .map_err(|_| RegionSetPersistentMapPairRejection::Allocation)?;
            if !has_exact_capacity(&words, count) {
                return Err(RegionSetPersistentMapPairRejection::Allocation);
            }
            for value in selection.values.iter() {
                let PreparedGetMapElementsValueSelection::Resident(pin) = value else {
                    unreachable!("resident selection")
                };
                words.push(pin.word);
            }
            finish_exact_box(words, count)
                .map_err(|_| RegionSetPersistentMapPairRejection::Allocation)
        })();
        match prepare {
            Ok(words) => Ok(Ok(words)),
            Err(rejection) => Err((
                selection,
                RegionSetPersistentMapPairFailure {
                    rejection,
                    retirement_incident: false,
                },
            )),
        }
    }

    /// Install the value selected for the current GetMapElements pair.
    ///
    /// The caller supplies the complete resident root inventory. Resident
    /// selection joins that inventory only as transaction-local suffix roots;
    /// persistent selections enter the same stopped replacement as private
    /// Fragment or HAMT imports. The returned existing-root cohort retains the
    /// complete inventory prefix followed by the transient suffix. Its sole GC
    /// wrapper publishes only the prefix and consumes the selected output.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "the fused selection install keeps root inventory, atom authority, and binary accounting explicit"
    )]
    pub fn install_get_map_elements_selection<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        complete_root_count: usize,
        complete_roots: impl Iterator<Item = ExecutionWord>,
        selection: PreparedGetMapElementsSelectionBatch,
        mut resolve_atom: impl AtomResolver<Error = ResolveError>,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<
        RegionSetOwnedTermCohortInstallCommit,
        RegionSetPersistentMapPairFailure<ResolveError>,
    > {
        fn fail<ResolveError>(
            rejection: RegionSetPersistentMapPairRejection<ResolveError>,
        ) -> RegionSetPersistentMapPairFailure<ResolveError> {
            RegionSetPersistentMapPairFailure {
                rejection,
                retirement_incident: false,
            }
        }

        fn map_fragment_rejection<ResolveError>(
            rejection: RegionSetFragmentInstallRejection,
        ) -> RegionSetPersistentMapPairRejection<ResolveError> {
            match rejection {
                RegionSetFragmentInstallRejection::TermDomain(rejection) => {
                    RegionSetPersistentMapPairRejection::TermDomain(rejection)
                }
                RegionSetFragmentInstallRejection::Root { .. }
                | RegionSetFragmentInstallRejection::OwnerStorageInvariant => {
                    RegionSetPersistentMapPairRejection::OwnerStorageInvariant
                }
                RegionSetFragmentInstallRejection::AllocationFailure => {
                    RegionSetPersistentMapPairRejection::Allocation
                }
                RegionSetFragmentInstallRejection::Capacity
                | RegionSetFragmentInstallRejection::YoungBinaryVHeapAccountingOverflow => {
                    RegionSetPersistentMapPairRejection::Capacity
                }
                RegionSetFragmentInstallRejection::DestinationVmMismatch
                | RegionSetFragmentInstallRejection::SourceVmMismatch
                | RegionSetFragmentInstallRejection::InvalidSource
                | RegionSetFragmentInstallRejection::PreparationPanicked
                | RegionSetFragmentInstallRejection::ExportedRootCountMismatch { .. } => {
                    RegionSetPersistentMapPairRejection::InvalidSource
                }
            }
        }

        let current_identity = self.root_scan_identity(lease).map_err(|rejection| {
            fail(RegionSetPersistentMapPairRejection::TermDomain(rejection))
        })?;
        if !current_identity.same_publication(&selection.identity) {
            return Err(fail(RegionSetPersistentMapPairRejection::InvalidSource));
        }

        let selected_count = selection.values.len();
        let mut pins = Vec::new();
        let mut pending = Vec::new();
        pins.try_reserve_exact(selected_count)
            .map_err(|_| fail(RegionSetPersistentMapPairRejection::Allocation))?;
        pending
            .try_reserve_exact(selected_count)
            .map_err(|_| fail(RegionSetPersistentMapPairRejection::Allocation))?;
        if !has_exact_capacity(&pins, selected_count)
            || !has_exact_capacity(&pending, selected_count)
        {
            return Err(fail(RegionSetPersistentMapPairRejection::Allocation));
        }
        let mut imported = Vec::new();
        imported
            .try_reserve_exact(selected_count)
            .map_err(|_| fail(RegionSetPersistentMapPairRejection::Allocation))?;
        if !has_exact_capacity(&imported, selected_count) {
            return Err(fail(RegionSetPersistentMapPairRejection::Allocation));
        }
        for value in selection.values {
            match value {
                PreparedGetMapElementsValueSelection::Resident(pin) => {
                    let pin_ordinal = pins.len();
                    pins.push(pin);
                    pending.push(PendingGetMapElementsBuildRoot::Resident { pin_ordinal });
                }
                PreparedGetMapElementsValueSelection::Imported(root) => {
                    let ordinal = imported.len();
                    imported.push(root);
                    pending.push(PendingGetMapElementsBuildRoot::Imported(
                        PendingPersistentMapPairRoot::Fragment(ordinal),
                    ));
                }
            }
        }
        let existing_roots = self
            .combine_complete_roots_and_pins(
                &current_identity,
                complete_root_count,
                complete_roots,
                pins,
            )
            .map_err(|rejection| {
                fail(match rejection {
                    RegionSetPinnedTermBatchRejection::CompleteRootCountMismatch { .. } => {
                        RegionSetPersistentMapPairRejection::Root {
                            index: complete_root_count,
                            rejection: RegionRootValidationRejection::OwnerStorageMalformed,
                        }
                    }
                    RegionSetPinnedTermBatchRejection::Pin { .. } => {
                        RegionSetPersistentMapPairRejection::InvalidSource
                    }
                    RegionSetPinnedTermBatchRejection::Allocation => {
                        RegionSetPersistentMapPairRejection::Allocation
                    }
                })
            })?;

        let mut fragment_terms = Vec::new();
        fragment_terms
            .try_reserve_exact(imported.len())
            .map_err(|_| fail(RegionSetPersistentMapPairRejection::Allocation))?;
        let mut nested_edges = Vec::<(PersistentNestedStoreEdge, usize)>::new();
        nested_edges
            .try_reserve_exact(imported.len())
            .map_err(|_| fail(RegionSetPersistentMapPairRejection::Allocation))?;
        let mut prepared_imports = Vec::new();
        prepared_imports
            .try_reserve_exact(imported.len())
            .map_err(|_| fail(RegionSetPersistentMapPairRejection::Allocation))?;
        for root in imported {
            let prepared = match root {
                PersistentMapPairRoot::Inline(immediate) => {
                    let word = if let Some(value) = immediate.as_small() {
                        ExecutionWord::small(value)
                            .map_err(|_| fail(RegionSetPersistentMapPairRejection::Capacity))?
                    } else if let Some(atom) = immediate.as_atom() {
                        let resolved = resolve_atom.resolve(atom.clone()).map_err(|rejection| {
                            fail(RegionSetPersistentMapPairRejection::AtomResolution(
                                rejection,
                            ))
                        })?;
                        if resolved.atom() != atom
                            || resolved.generation() != 0
                            || resolved.reserved() != 0
                        {
                            return Err(fail(RegionSetPersistentMapPairRejection::AtomIdentity));
                        }
                        ExecutionWord::atom(resolved.index())
                            .map_err(|_| fail(RegionSetPersistentMapPairRejection::Capacity))?
                    } else if immediate.is_empty_tuple() {
                        ExecutionWord::empty_tuple()
                    } else if immediate.is_nil() {
                        ExecutionWord::nil()
                    } else {
                        return Err(fail(RegionSetPersistentMapPairRejection::InvalidSource));
                    };
                    PendingPersistentMapPairRoot::Inline(word)
                }
                PersistentMapPairRoot::Fragment(root) => {
                    let ordinal = fragment_terms.len();
                    fragment_terms.push(OwnedTerm::from_persistent_map_pair_fragment(root));
                    PendingPersistentMapPairRoot::Fragment(ordinal)
                }
                PersistentMapPairRoot::NestedMap(edge) => {
                    let ordinal = if let Some((_, ordinal)) = nested_edges
                        .iter()
                        .find(|(candidate, _)| candidate.same_store(&edge))
                    {
                        *ordinal
                    } else {
                        // One original edge contributes one role to the same
                        // backing cohort as every ordinary Fragment input.
                        let (fragment, _) = seal_nested_store_owned_fragment(lease, &edge)
                            .map_err(|_| fail(RegionSetPersistentMapPairRejection::Allocation))?;
                        let owned = fragment
                            .into_detached_root(0)
                            .map_err(|_| fail(RegionSetPersistentMapPairRejection::InvalidSource))?
                            .into_owned()
                            .map_err(|_| fail(RegionSetPersistentMapPairRejection::Allocation))?;
                        let ordinal = fragment_terms.len();
                        fragment_terms.push(owned);
                        nested_edges.push((edge, ordinal));
                        ordinal
                    };
                    PendingPersistentMapPairRoot::Fragment(ordinal)
                }
            };
            prepared_imports.push(prepared);
        }

        let (fragment_roles, shared_sources) = if fragment_terms.is_empty() {
            (
                Vec::<PreparedOwnedTermImportRole>::new().into_boxed_slice(),
                Vec::<PreparedSharedOwnedTermImport>::new().into_boxed_slice(),
            )
        } else {
            OwnedTerm::prepare_same_vm_process_import_batch(
                fragment_terms,
                |_| -> Result<AtomIndex, core::convert::Infallible> {
                    unreachable!("persistent pair Fragment roles contain no portable atoms")
                },
            )
            .map_err(|_| fail(RegionSetPersistentMapPairRejection::InvalidSource))?
            .into_import_parts()
        };
        let finish_import = |root: PendingPersistentMapPairRoot| -> Result<
            PersistentMapPairBuildRoot,
            RegionSetPersistentMapPairFailure<ResolveError>,
        > {
            match root {
                PendingPersistentMapPairRoot::Inline(word) => {
                    Ok(PersistentMapPairBuildRoot::Inline(word))
                }
                PendingPersistentMapPairRoot::Fragment(ordinal) => {
                    match fragment_roles.get(ordinal) {
                        Some(PreparedOwnedTermImportRole::SharedRoot { source, root }) => {
                            Ok(PersistentMapPairBuildRoot::Fragment {
                                source: *source,
                                root: *root,
                            })
                        }
                        _ => Err(fail(RegionSetPersistentMapPairRejection::InvalidSource)),
                    }
                }
            }
        };
        let mut finished_imports = prepared_imports
            .into_iter()
            .map(finish_import)
            .collect::<Result<Vec<_>, _>>()?
            .into_iter();
        let mut roles = Vec::new();
        roles
            .try_reserve_exact(selected_count)
            .map_err(|_| fail(RegionSetPersistentMapPairRejection::Allocation))?;
        for role in pending {
            roles.push(match role {
                PendingGetMapElementsBuildRoot::Resident { pin_ordinal } => {
                    GetMapElementsBuildRoot::Resident {
                        root_ordinal: complete_root_count
                            .checked_add(pin_ordinal)
                            .ok_or_else(|| fail(RegionSetPersistentMapPairRejection::Capacity))?,
                    }
                }
                PendingGetMapElementsBuildRoot::Imported(_) => GetMapElementsBuildRoot::Imported(
                    finished_imports
                        .next()
                        .ok_or_else(|| fail(RegionSetPersistentMapPairRejection::InvalidSource))?,
                ),
            });
        }
        if finished_imports.next().is_some() {
            return Err(fail(RegionSetPersistentMapPairRejection::InvalidSource));
        }

        let mut transits = Vec::new();
        transits
            .try_reserve_exact(shared_sources.len())
            .map_err(|_| fail(RegionSetPersistentMapPairRejection::Allocation))?;
        let mut remaining = shared_sources.into_vec().into_iter();
        while let Some(source) = remaining.next() {
            let (_, binding) = match self.begin_fragment_heap_copy(lease) {
                Ok(pair) => pair,
                Err(rejection) => {
                    let terminal = source.reject_heap_copy_destination(rejection);
                    #[allow(
                        clippy::unnecessary_fold,
                        reason = "every rejected source must retire even after an earlier retirement panic"
                    )]
                    let retirement_incident = remaining.fold(false, |incident, source| {
                        source
                            .reject_heap_copy_destination(rejection)
                            .retirement_panicked
                            || incident
                    });
                    return Err(RegionSetPersistentMapPairFailure {
                        rejection: RegionSetPersistentMapPairRejection::TermDomain(rejection),
                        retirement_incident: terminal.retirement_panicked || retirement_incident,
                    });
                }
            };
            transits.push(source.into_import_heap_copy_transit(binding));
        }

        self.with_owned(|owner| {
            let output_plan = MultiFragmentOutputPlan::GetMapElements(GetMapElementsBuildPlan {
                roots: roles.into_boxed_slice(),
            });
            match owner.install_multi_fragment_copy_with_output(
                lease,
                existing_roots,
                transits,
                output_plan,
                binary_vheap_base,
                &OwnedTermImportBatchFaultSelector::default(),
            ) {
                Ok(success) => {
                    let result = Ok(RegionSetOwnedTermCohortInstallCommit {
                        rewritten_existing_roots: Some(success.existing_roots),
                        exported_roots: success.exported_roots,
                        report: RegionSetFragmentInstallReport {
                            imported_allocation_words: success.imported_allocation_words,
                            exported_roots: selected_count,
                            replacement_young_binary_words: success.replacement_young_binary_words,
                            replacement_old_binary_words: success.replacement_old_binary_words,
                            imported_young_binary_words: success.imported_binary_vheap.young_words,
                            imported_young_binary_leases: success
                                .imported_binary_vheap
                                .young_leases,
                            placed_in_fragment: success.placed_in_fragment,
                        },
                        fragment_span: None,
                        literal_area_admissions: success.literal_area_admissions,
                        retirement_incident: success.retirement_incident.is_some(),
                    });
                    (success.owner, result)
                }
                Err(failure) => {
                    let result = Err(RegionSetPersistentMapPairFailure {
                        rejection: map_fragment_rejection(map_fragment_install_rejection(
                            failure.rejection,
                        )),
                        retirement_incident: failure.retirement_incident.is_some(),
                    });
                    (failure.owner, result)
                }
            }
        })
    }

    /// Import one complete unique Fragment root cohort into this stopped owner.
    ///
    /// The caller supplies an exactly allocated copy of every preexisting
    /// root. Candidate planning rewrites that cohort and the Fragment's
    /// complete exported roots in one replacement allocation. The caller keeps
    /// the real holder slots unchanged until this method commits and returns
    /// the rewritten cohort. Every failure restores the sole RegionSet handle
    /// and retires the consumed Fragment.
    ///
    /// # Errors
    ///
    /// Returns an exact prepublication rejection plus any contained source
    /// retirement incident. An error never publishes a destination owner.
    #[doc(hidden)]
    pub fn install_fragment_root_batch(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        fragment: SealedUniqueFragment,
        expected_exported_roots: usize,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<RegionSetFragmentInstallCommit, RegionSetFragmentInstallFailure> {
        self.install_fragment_root_batch_inner(
            lease,
            existing_roots,
            fragment,
            expected_exported_roots,
            binary_vheap_base,
            FragmentHeapCopyFaultSelector::default(),
        )
    }

    /// Import one selected root from a complete unique Fragment backing.
    ///
    /// Planning starts only at the selected root. Owners reachable solely
    /// from unselected declared roots are not cloned or charged to the
    /// destination and retire with the consumed source backing.
    fn install_selected_fragment_root(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        selected: SelectedUniqueFragmentRoot,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<RegionSetFragmentInstallCommit, RegionSetFragmentInstallFailure> {
        let transit = self
            .prepare_selected_fragment_heap_copy_transit(lease, selected)
            .map_err(|failure| RegionSetFragmentInstallFailure {
                rejection: map_fragment_install_rejection(failure.rejection),
                retirement_incident: failure.retirement_incident.is_some(),
            })?;
        self.install_fragment_transit_inner(
            lease,
            existing_roots,
            transit,
            1,
            binary_vheap_base,
            None,
            None,
            FragmentHeapCopyFaultSelector::default(),
        )
    }

    /// Install one opaque exact detached value in this owner.
    ///
    /// Inline atoms retain the exact source-resolved [`AtomIndex`], so this
    /// operation performs no atom admission or registry mutation. Selected
    /// Fragment values traverse only their one checked root.
    #[doc(hidden)]
    pub fn install_detached_term(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        detached: DetachedTerm,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<RegionSetDetachedTermInstallCommit, RegionSetFragmentInstallFailure> {
        match detached.into_storage() {
            DetachedTermStorage::Inline(inline) => {
                let exported_root = match inline {
                    DetachedInlineTerm::Small(value) => self.small_word(value),
                    DetachedInlineTerm::Atom(atom) => self.atom_word(&atom),
                    DetachedInlineTerm::EmptyTuple => Ok(ExecutionWord::empty_tuple()),
                    DetachedInlineTerm::Nil => Ok(self.nil_word()),
                }
                .map_err(|_| RegionSetFragmentInstallFailure {
                    rejection: RegionSetFragmentInstallRejection::OwnerStorageInvariant,
                    retirement_incident: false,
                })?;
                Ok(RegionSetDetachedTermInstallCommit {
                    rewritten_existing_roots: None,
                    exported_root,
                    report: RegionSetFragmentInstallReport {
                        imported_allocation_words: 0,
                        exported_roots: 1,
                        replacement_young_binary_words: binary_vheap_base.young_binary_words,
                        replacement_old_binary_words: binary_vheap_base.old_binary_words,
                        imported_young_binary_words: 0,
                        imported_young_binary_leases: 0,
                        placed_in_fragment: false,
                    },
                    retirement_incident: false,
                })
            }
            DetachedTermStorage::UniqueFragmentRoot(selected) => {
                let commit = self.install_selected_fragment_root(
                    lease,
                    existing_roots,
                    selected,
                    binary_vheap_base,
                )?;
                assert_eq!(
                    commit.exported_roots.len(),
                    1,
                    "selected Fragment planning publishes exactly one root"
                );
                Ok(RegionSetDetachedTermInstallCommit {
                    rewritten_existing_roots: Some(commit.rewritten_existing_roots),
                    exported_root: commit.exported_roots[0],
                    report: commit.report,
                    retirement_incident: commit.retirement_incident,
                })
            }
        }
    }

    /// Install one already prepared owned value into this same-VM owner.
    ///
    /// Portable atom resolution and validation completed before this call.
    /// A compound shared root passes through the same selected-root copy plan
    /// as a detached value, but consuming this capability releases only its
    /// shared root clone and leaves every sibling [`crate::OwnedTerm`] valid.
    #[doc(hidden)]
    pub fn install_prepared_same_vm_owned_term(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        prepared: PreparedOwnedTerm,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<RegionSetDetachedTermInstallCommit, RegionSetFragmentInstallFailure> {
        match prepared.into_storage() {
            PreparedOwnedTermStorage::Inline(inline) => {
                let exported_root = match inline {
                    DetachedInlineTerm::Small(value) => self.small_word(value),
                    DetachedInlineTerm::Atom(atom) => self.atom_word(&atom),
                    DetachedInlineTerm::EmptyTuple => Ok(ExecutionWord::empty_tuple()),
                    DetachedInlineTerm::Nil => Ok(self.nil_word()),
                }
                .map_err(|_| RegionSetFragmentInstallFailure {
                    rejection: RegionSetFragmentInstallRejection::OwnerStorageInvariant,
                    retirement_incident: false,
                })?;
                Ok(RegionSetDetachedTermInstallCommit {
                    rewritten_existing_roots: None,
                    exported_root,
                    report: RegionSetFragmentInstallReport {
                        imported_allocation_words: 0,
                        exported_roots: 1,
                        replacement_young_binary_words: binary_vheap_base.young_binary_words,
                        replacement_old_binary_words: binary_vheap_base.old_binary_words,
                        imported_young_binary_words: 0,
                        imported_young_binary_leases: 0,
                        placed_in_fragment: false,
                    },
                    retirement_incident: false,
                })
            }
            PreparedOwnedTermStorage::SharedFragmentRoot(selected) => {
                let transit = self
                    .prepare_shared_fragment_heap_copy_transit(lease, selected)
                    .map_err(|failure| RegionSetFragmentInstallFailure {
                        rejection: map_fragment_install_rejection(failure.rejection),
                        retirement_incident: failure.retirement_incident.is_some(),
                    })?;
                let commit = self.install_fragment_transit_inner(
                    lease,
                    existing_roots,
                    transit,
                    1,
                    binary_vheap_base,
                    None,
                    None,
                    FragmentHeapCopyFaultSelector::default(),
                )?;
                assert_eq!(
                    commit.exported_roots.len(),
                    1,
                    "one owned Fragment root publishes one destination root"
                );
                Ok(RegionSetDetachedTermInstallCommit {
                    rewritten_existing_roots: Some(commit.rewritten_existing_roots),
                    exported_root: commit.exported_roots[0],
                    report: commit.report,
                    retirement_incident: commit.retirement_incident,
                })
            }
            PreparedOwnedTermStorage::PersistentTermValue(source) => {
                let mut terms = Vec::new();
                terms
                    .try_reserve_exact(1)
                    .map_err(|_| RegionSetFragmentInstallFailure {
                        rejection: RegionSetFragmentInstallRejection::AllocationFailure,
                        retirement_incident: false,
                    })?;
                terms.push(OwnedTerm {
                    storage: crate::execution_word::fragment_lifecycle::OwnedTermStorage::PersistentTermValue(source),
                });
                let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
                    terms,
                    |_atom| -> Result<AtomIndex, core::convert::Infallible> {
                        unreachable!("a persistent value source is compound")
                    },
                )
                .map_err(|rejection| RegionSetFragmentInstallFailure {
                    rejection: match rejection {
                        crate::OwnedTermImportBatchPreparationRejection::Storage => {
                            RegionSetFragmentInstallRejection::AllocationFailure
                        }
                        _ => RegionSetFragmentInstallRejection::OwnerStorageInvariant,
                    },
                    retirement_incident: false,
                })?;
                let commit = self.install_prepared_same_vm_owned_term_import_batch(
                    lease,
                    existing_roots,
                    prepared,
                    binary_vheap_base,
                )?;
                assert_eq!(commit.exported_roots.len(), 1);
                Ok(RegionSetDetachedTermInstallCommit {
                    rewritten_existing_roots: commit.rewritten_existing_roots,
                    exported_root: commit.exported_roots[0],
                    report: commit.report,
                    retirement_incident: commit.retirement_incident,
                })
            }
            PreparedOwnedTermStorage::PersistentMap(edge) => {
                let mut terms = Vec::new();
                terms
                    .try_reserve_exact(1)
                    .map_err(|_| RegionSetFragmentInstallFailure {
                        rejection: RegionSetFragmentInstallRejection::AllocationFailure,
                        retirement_incident: false,
                    })?;
                terms.push(OwnedTerm {
                    storage:
                        crate::execution_word::fragment_lifecycle::OwnedTermStorage::PersistentMap(
                            edge,
                        ),
                });
                let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
                    terms,
                    |_atom| -> Result<AtomIndex, core::convert::Infallible> {
                        unreachable!("a persistent map source is compound")
                    },
                )
                .map_err(|rejection| RegionSetFragmentInstallFailure {
                    rejection: match rejection {
                        crate::OwnedTermImportBatchPreparationRejection::Storage => {
                            RegionSetFragmentInstallRejection::AllocationFailure
                        }
                        _ => RegionSetFragmentInstallRejection::OwnerStorageInvariant,
                    },
                    retirement_incident: false,
                })?;
                let commit = self.install_prepared_same_vm_owned_term_import_batch(
                    lease,
                    existing_roots,
                    prepared,
                    binary_vheap_base,
                )?;
                assert_eq!(commit.exported_roots.len(), 1);
                Ok(RegionSetDetachedTermInstallCommit {
                    rewritten_existing_roots: commit.rewritten_existing_roots,
                    exported_root: commit.exported_roots[0],
                    report: commit.report,
                    retirement_incident: commit.retirement_incident,
                })
            }
        }
    }

    fn prepare_module_literal_batch_outputs(
        &self,
        roles: &[PreparedModuleLiteralValueBatchRole],
    ) -> Result<Box<[ExecutionWord]>, FragmentHeapCopyRejection> {
        let mut outputs = Vec::new();
        if outputs.try_reserve_exact(roles.len()).is_err()
            || !has_exact_capacity(&outputs, roles.len())
        {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        for role in roles {
            let word = match match role {
                PreparedModuleLiteralValueBatchRole::Inline(
                    ActivatedModuleLiteralInline::Small(value),
                ) => self.small_word(*value),
                PreparedModuleLiteralValueBatchRole::Inline(
                    ActivatedModuleLiteralInline::Atom(atom),
                ) => self.atom_word(atom),
                PreparedModuleLiteralValueBatchRole::Inline(
                    ActivatedModuleLiteralInline::EmptyTuple,
                ) => Ok(ExecutionWord::empty_tuple()),
                PreparedModuleLiteralValueBatchRole::Inline(ActivatedModuleLiteralInline::Nil) => {
                    Ok(self.nil_word())
                }
                PreparedModuleLiteralValueBatchRole::SharedRoot { .. } => Ok(self.nil_word()),
            } {
                Ok(word) => word,
                Err(_) => {
                    return Err(FragmentHeapCopyRejection::Destination);
                }
            };
            outputs.push(word);
        }
        let outputs = match finish_exact_box(outputs, roles.len()) {
            Ok(outputs) => outputs,
            Err(_) => {
                return Err(FragmentHeapCopyRejection::Allocation);
            }
        };
        Ok(outputs)
    }

    /// Consume an immediate-only activated batch without changing the owner.
    ///
    /// `Ok(Ok(words))` returns qualified immediate outputs. `Ok(Err(batch))`
    /// retains a compound batch for the ordinary complete-inventory install.
    /// No existing word, heap policy, owner generation, or scope epoch changes.
    ///
    /// # Errors
    ///
    /// Returns the original batch with a typed source, destination, encoding,
    /// or scratch refusal. No source enters transit or retires in this call.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "nested results distinguish ready output, unchanged fallback batch, and refusal retaining the original batch"
    )]
    pub fn try_install_prepared_inline_module_literal_batch(
        &self,
        lease: &SchedulerTermLease,
        prepared: PreparedModuleLiteralValueBatch,
    ) -> Result<
        Result<Box<[ExecutionWord]>, PreparedModuleLiteralValueBatch>,
        (
            PreparedModuleLiteralValueBatch,
            RegionSetFragmentInstallFailure,
        ),
    > {
        self.try_install_prepared_inline_module_literal_batch_inner(
            lease,
            prepared,
            OwnedTermImportBatchFaultSelector::default(),
        )
    }

    #[allow(
        clippy::type_complexity,
        reason = "nested results distinguish ready output, unchanged fallback batch, and refusal retaining the original batch"
    )]
    pub(super) fn try_install_prepared_inline_module_literal_batch_inner(
        &self,
        lease: &SchedulerTermLease,
        prepared: PreparedModuleLiteralValueBatch,
        faults: OwnedTermImportBatchFaultSelector,
    ) -> Result<
        Result<Box<[ExecutionWord]>, PreparedModuleLiteralValueBatch>,
        (
            PreparedModuleLiteralValueBatch,
            RegionSetFragmentInstallFailure,
        ),
    > {
        if prepared.has_shared_sources() {
            return Ok(Err(prepared));
        }
        let outputs = (|| {
            if !prepared.matches_source_lease(lease) {
                return Err(RegionSetFragmentInstallRejection::SourceVmMismatch);
            }
            self.root_scan_identity(lease)
                .map_err(RegionSetFragmentInstallRejection::TermDomain)?;
            faults
                .check(OwnedTermImportBatchFaultPoint::BeforeOutputScratch)
                .map_err(map_fragment_install_rejection)?;
            self.prepare_module_literal_batch_outputs(prepared.roles())
                .map_err(map_fragment_install_rejection)
        })();
        match outputs {
            Ok(outputs) => Ok(Ok(outputs)),
            Err(rejection) => Err((
                prepared,
                RegionSetFragmentInstallFailure {
                    rejection,
                    retirement_incident: false,
                },
            )),
        }
    }

    /// Consume fitting activated graphs and admitted public area roots in one tail write.
    ///
    /// Shape and capacity misses return the original batch for complete-root
    /// installation. Existing resident roots and descriptors retain their loci;
    /// Flat maps and external funs occupy checked vacant slots without binary leases;
    /// area roots use a checked binding and no copied direct words. Refusal
    /// preserves the exact source batch and publication epoch.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "ready, unchanged fallback, and retained refusal have distinct ownership terminals"
    )]
    pub fn try_install_prepared_direct_module_literal_batch(
        &mut self,
        lease: &SchedulerTermLease,
        prepared: PreparedModuleLiteralValueBatch,
        binary_base: RegionSetFragmentInstallVHeapBase,
        charge: impl FnMut(usize),
    ) -> Result<
        Result<RegionSetOwnedTermCohortInstallCommit, PreparedModuleLiteralValueBatch>,
        (
            PreparedModuleLiteralValueBatch,
            RegionSetFragmentInstallFailure,
        ),
    > {
        self.try_install_prepared_direct_module_literal_batch_inner(
            lease,
            prepared,
            binary_base,
            OwnedTermImportBatchFaultSelector::default(),
            charge,
        )
    }

    /// The word of the copy an earlier move of this activated literal left in
    /// the process, qualified against the open source loan, or `None` when no
    /// surviving origin exists.
    ///
    /// This is the one qualification both the batch reuse and the inline query
    /// run: the selection's VM, the surviving literal-origin lookup, and the
    /// destination-side coordinate check. Work is reported through the two
    /// counters so a caller that charges for it can; a caller that does not
    /// ignores them.
    fn reused_literal_word<'activation>(
        &self,
        vm_matches: bool,
        selection: &crate::ActivatedModuleLiteralSelection<'activation>,
        source: &RegionSetCore,
        qualification_work: &mut usize,
    ) -> Result<Option<ExecutionWord>, FragmentHeapCopyRejection> {
        if !vm_matches {
            return Err(FragmentHeapCopyRejection::Admission(
                FragmentHeapCopyAdmissionRejection::SourceVmMismatch,
            ));
        }
        let mut lookup_failure = None;
        let mut reused_word = None;
        let reused = selection.qualify_reused_roots_in_vm(
            vm_matches,
            |qualification, vm, fragment, root| {
                match source.lookup_borrowed_literal_origin(
                    qualification,
                    vm,
                    fragment,
                    root,
                ) {
                    Ok(word) => {
                        reused_word = word;
                        Ok(word.is_some())
                    }
                    Err(failure) => {
                        lookup_failure = Some(failure);
                        Err(crate::execution_word::fragment_lifecycle::ModuleLiteralImportPreparationRejection::InvalidRoot)
                    }
                }
            },
            |work| *qualification_work = qualification_work.saturating_add(work),
        );
        if let Some(failure) = lookup_failure {
            return Err(failure);
        }
        if !reused.map_err(|_| FragmentHeapCopyRejection::InvalidRoot)? {
            return Ok(None);
        }
        if let Some(word) = reused_word {
            return Ok(Some(word));
        }
        selection
            .with_reused_output(
                |inline| match inline {
                    ActivatedModuleLiteralInline::Small(value) => self
                        .small_word(*value)
                        .map_err(|_| FragmentHeapCopyRejection::Destination),
                    ActivatedModuleLiteralInline::Atom(atom) => self
                        .atom_word(atom)
                        .map_err(|_| FragmentHeapCopyRejection::Destination),
                    ActivatedModuleLiteralInline::EmptyTuple => Ok(ExecutionWord::empty_tuple()),
                    ActivatedModuleLiteralInline::Nil => Ok(self.nil_word()),
                },
                |_, _, _, _| {
                    // The same immutable selection just qualified this exact
                    // source root and its current destination word.
                    reused_word.ok_or(FragmentHeapCopyRejection::InvalidReference)
                },
            )
            .map_err(|_| FragmentHeapCopyRejection::InvalidRoot)?
            .map(Some)
    }

    /// A surviving process-owned copy of this activated literal, read without
    /// publishing anything. An Area binding serves its public roots directly.
    ///
    /// Returns the word that `try_reuse_activated_module_literals` would hand
    /// back for the same selection, and `None` for a literal never copied, one
    /// whose copy a collection moved or dropped, and every refusal. A `None`
    /// is not an error: the caller runs the installing path, which refreshes
    /// the origin and reports any real failure. Nothing is bound or reserved,
    /// because the word already belongs to this owner and the caller writes it
    /// to a register or retained argument holder before any collection can run.
    ///
    /// The caller is the running process on its own heap and has already
    /// established that the selection's module belongs to its VM. A literal
    /// origin records the VM it was copied for, and the lookup requires it to
    /// match the selection's, so a selection from another VM finds none.
    #[doc(hidden)]
    #[must_use]
    pub fn reused_module_literal_word(
        &self,
        selection: &crate::ActivatedModuleLiteralSelection<'_>,
    ) -> Option<ExecutionWord> {
        let core = self.live_header().ok()?;
        let mut qualification_work = 0;
        self.reused_literal_word(true, selection, core, &mut qualification_work)
            .ok()
            .flatten()
    }

    /// Reuse a complete borrowed activated selection without import preparation.
    ///
    /// `select` must lend the same ordered selection on every call.
    ///
    /// # Errors
    /// Returns a typed qualification, destination or scratch refusal before any
    /// output publication. A missing origin leaves the owner unchanged.
    #[doc(hidden)]
    pub fn try_reuse_activated_module_literals<'activation>(
        &self,
        lease: &SchedulerTermLease,
        count: usize,
        select: impl FnMut(
            usize,
        ) -> Result<
            crate::ActivatedModuleLiteralSelection<'activation>,
            crate::ModuleLiteralValueBatchPreparationRejection,
        >,
        charge: impl FnMut(usize),
    ) -> Result<Option<Box<[ExecutionWord]>>, RegionSetFragmentInstallFailure> {
        self.try_reuse_activated_module_literals_inner(
            lease,
            count,
            select,
            charge,
            OwnedTermImportBatchFaultSelector::default(),
        )
    }

    pub(super) fn try_reuse_activated_module_literals_inner<'activation>(
        &self,
        lease: &SchedulerTermLease,
        count: usize,
        mut select: impl FnMut(
            usize,
        ) -> Result<
            crate::ActivatedModuleLiteralSelection<'activation>,
            crate::ModuleLiteralValueBatchPreparationRejection,
        >,
        mut charge: impl FnMut(usize),
        faults: OwnedTermImportBatchFaultSelector,
    ) -> Result<Option<Box<[ExecutionWord]>>, RegionSetFragmentInstallFailure> {
        let copy_faults = faults.copy_selector();
        let attempt = (|| {
            if count == 0 {
                return Err(FragmentHeapCopyRejection::InvalidRoot);
            }
            // Preserve source-before-destination qualification precedence.
            for index in 0..count {
                charge(128);
                let selection =
                    select(index).map_err(|_| FragmentHeapCopyRejection::InvalidRoot)?;
                if !selection.matches_reuse_vm(lease) {
                    return Err(FragmentHeapCopyRejection::Admission(
                        FragmentHeapCopyAdmissionRejection::SourceVmMismatch,
                    ));
                }
            }
            self.root_scan_identity(lease)
                .map_err(FragmentHeapCopyRejection::TermDomain)?;
            let (destination, _binding) = self
                .begin_fragment_heap_copy(lease)
                .map_err(FragmentHeapCopyRejection::TermDomain)?;
            let source = LiveB5Source::open_region_set_detach(self)
                .map_err(map_fragment_relocation_rejection)?;
            copy_faults.check(FragmentHeapCopyFaultPoint::BeforePlanning)?;
            // This scratch is the original unpublished output cohort. Defer
            // scratch refusal until source qualification has established that
            // every origin survives, preserving the original miss precedence.
            let mut outputs = Vec::new();
            let output_scratch_ready =
                outputs.try_reserve_exact(count).is_ok() && has_exact_capacity(&outputs, count);
            for index in 0..count {
                faults.check(OwnedTermImportBatchFaultPoint::BeforeSourceAdmission(
                    index + 1,
                ))?;
                // Charge selection work separately from actual visited origins.
                charge(128);
                let selection =
                    select(index).map_err(|_| FragmentHeapCopyRejection::InvalidRoot)?;
                if !selection.matches_reuse_vm(lease) {
                    return Err(FragmentHeapCopyRejection::Admission(
                        FragmentHeapCopyAdmissionRejection::SourceVmMismatch,
                    ));
                }
                let mut qualification_work = 0_usize;
                let word = self.reused_literal_word(
                    selection.matches_reuse_vm(lease),
                    &selection,
                    source.core,
                    &mut qualification_work,
                );
                // Retain attempted work even when the qualified lookup refuses.
                charge(qualification_work);
                let Some(word) = word? else {
                    return Ok(None);
                };
                if output_scratch_ready {
                    // The source loan and destination binding remain immutable
                    // until final publication validation; retain this qualified
                    // word instead of repeating its qualification and lookup.
                    outputs.push(word);
                }
            }
            copy_faults.check(FragmentHeapCopyFaultPoint::AfterPlanning)?;
            faults.check(OwnedTermImportBatchFaultPoint::AfterCumulativeLayout)?;
            faults.check(OwnedTermImportBatchFaultPoint::BeforeOutputScratch)?;
            if !output_scratch_ready {
                return Err(FragmentHeapCopyRejection::Allocation);
            }
            for index in 0..count {
                copy_faults.check(FragmentHeapCopyFaultPoint::AfterExportedRoot(index + 1))?;
            }
            let outputs = finish_exact_box(outputs, count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            copy_faults.check(FragmentHeapCopyFaultPoint::AfterCandidateValidation)?;
            copy_faults.check(FragmentHeapCopyFaultPoint::BeforeFinalMatch)?;
            self.publication_marker()
                .map_err(|_| FragmentHeapCopyRejection::Destination)?
                .validate_fragment_heap_copy_destination(&destination, lease)
                .map_err(|rejection| {
                    FragmentHeapCopyRejection::Admission(
                        FragmentHeapCopyAdmissionRejection::Binding(rejection),
                    )
                })?;
            copy_faults.check(FragmentHeapCopyFaultPoint::BeforeSwap)?;
            Ok(Some(outputs))
        })();
        attempt.map_err(|rejection| RegionSetFragmentInstallFailure {
            rejection: map_fragment_install_rejection(rejection),
            retirement_incident: false,
        })
    }

    #[allow(
        clippy::type_complexity,
        reason = "every refusal retains the same original batch"
    )]
    pub(super) fn try_install_prepared_direct_module_literal_batch_inner(
        &mut self,
        lease: &SchedulerTermLease,
        prepared: PreparedModuleLiteralValueBatch,
        binary_base: RegionSetFragmentInstallVHeapBase,
        faults: OwnedTermImportBatchFaultSelector,
        mut charge: impl FnMut(usize),
    ) -> Result<
        Result<RegionSetOwnedTermCohortInstallCommit, PreparedModuleLiteralValueBatch>,
        (
            PreparedModuleLiteralValueBatch,
            RegionSetFragmentInstallFailure,
        ),
    > {
        let qualify = (|| {
            if !prepared.matches_source_lease(lease) {
                return Err(RegionSetFragmentInstallRejection::SourceVmMismatch);
            }
            self.root_scan_identity(lease)
                .map_err(RegionSetFragmentInstallRejection::TermDomain)?;
            Ok(())
        })();
        if let Err(rejection) = qualify {
            return Err((
                prepared,
                RegionSetFragmentInstallFailure {
                    rejection,
                    retirement_incident: false,
                },
            ));
        }
        let (roles, shared, source_vm) = prepared.into_nonmoving_parts();
        let mut shared = shared.into_vec();
        let mut sources = Vec::new();
        if sources.try_reserve_exact(shared.len()).is_err() {
            return Err((
                PreparedModuleLiteralValueBatch::from_nonmoving_parts(
                    roles,
                    shared.into_boxed_slice(),
                    source_vm,
                ),
                RegionSetFragmentInstallFailure {
                    rejection: map_fragment_install_rejection(
                        FragmentHeapCopyRejection::Allocation,
                    ),
                    retirement_incident: false,
                },
            ));
        }
        sources.extend(
            shared
                .drain(..)
                .map(PreparedSharedModuleLiteralImport::into_nonmoving_copy_source),
        );
        let copy_faults = faults.copy_selector();
        let attempt = (|| {
            copy_faults.check(FragmentHeapCopyFaultPoint::BeforePlanning)?;
            faults.check(OwnedTermImportBatchFaultPoint::BeforeOutputScratch)?;
            let mut outputs = self.prepare_module_literal_batch_outputs(&roles)?;
            let (destination, _binding) = self
                .begin_fragment_heap_copy(lease)
                .map_err(FragmentHeapCopyRejection::TermDomain)?;
            let source = LiveB5Source::open_region_set_detach(self)
                .map_err(map_fragment_relocation_rejection)?;
            // A surviving origin already owns the complete immutable graph.
            // Qualify every declared root before returning any role, without
            // rebuilding the discovery collections for those resident graphs.
            let mut all_reused = true;
            // Resident-only qualification remains valid throughout this same
            // immutable source loan. Earlier plans still need their own lookup.
            let mut first_resident_miss = None;
            for (index, fragment) in sources.iter().enumerate() {
                fragment
                    .prepare_literal_area_admissions(Some(&sources[..index]))
                    .map_err(FragmentHeapCopyRejection::from)?;
                faults.check(OwnedTermImportBatchFaultPoint::BeforeSourceAdmission(
                    index + 1,
                ))?;
                if !fragment.vm().same_vm(&lease.vm_identity_domain()) {
                    return Err(FragmentHeapCopyRejection::Admission(
                        FragmentHeapCopyAdmissionRejection::SourceVmMismatch,
                    ));
                }
                for ordinal in 0..fragment.root_count() {
                    let root = fragment
                        .resolve_root(ordinal)
                        .map_err(|_| FragmentHeapCopyRejection::InvalidRoot)?;
                    if source
                        .lookup_literal_area_coordinate_charging(
                            &lease.vm_identity_domain(),
                            fragment,
                            root,
                            &mut charge,
                        )?
                        .is_none()
                    {
                        first_resident_miss = Some((index, root));
                        all_reused = false;
                        break;
                    }
                }
                if !all_reused {
                    break;
                }
                faults.check(OwnedTermImportBatchFaultPoint::AfterSourcePlan(index + 1))?;
            }
            if all_reused {
                copy_faults.check(FragmentHeapCopyFaultPoint::AfterPlanning)?;
                faults.check(OwnedTermImportBatchFaultPoint::AfterCumulativeLayout)?;
                let mut exported_count = 0usize;
                for fragment in &sources {
                    for _ in 0..fragment.root_count() {
                        exported_count = exported_count
                            .checked_add(1)
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        copy_faults.check(FragmentHeapCopyFaultPoint::AfterExportedRoot(
                            exported_count,
                        ))?;
                    }
                }
                for (output, role) in outputs.iter_mut().zip(roles.iter()) {
                    if let PreparedModuleLiteralValueBatchRole::SharedRoot {
                        source: source_index,
                        root,
                    } = role
                    {
                        let fragment = sources
                            .get(*source_index)
                            .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                        let root = fragment
                            .resolve_root(*root)
                            .map_err(|_| FragmentHeapCopyRejection::InvalidRoot)?;
                        let coordinate = source
                            .lookup_literal_area_coordinate_charging(
                                &lease.vm_identity_domain(),
                                fragment,
                                root,
                                &mut charge,
                            )?
                            .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                        *output = match coordinate {
                            LiteralResidentCoordinate::LocalPid { id, serial } => {
                                ExecutionWord::local_pid(id, serial)
                                    .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
                            }
                            LiteralResidentCoordinate::EmptyTuple => ExecutionWord::empty_tuple(),
                            LiteralResidentCoordinate::Direct { space, index, kind } => {
                                let word = source
                                    .direct_root_word(space, index)
                                    .map_err(map_fragment_relocation_rejection)?;
                                if !matches!(word.decode(), Ok(DecodedExecutionWord::Direct(reference)) if reference.kind() == kind)
                                {
                                    return Err(FragmentHeapCopyRejection::InvalidReference);
                                }
                                word
                            }
                            LiteralResidentCoordinate::Cold { kind, slot, offset } => {
                                ExecutionWord::external(kind, slot, offset)
                                    .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
                            }
                        };
                    }
                }
                let first_byte = source.descriptor.young_len / STARTS_PER_BYTE;
                let end_byte = packed_start_bytes(source.descriptor.young_len)
                    .map_err(map_fragment_build_rejection)?;
                for byte in first_byte..end_byte {
                    copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedStartByte(
                        byte - first_byte + 1,
                    ))?;
                }
                copy_faults.check(FragmentHeapCopyFaultPoint::AfterCandidateValidation)?;
                copy_faults.check(FragmentHeapCopyFaultPoint::BeforeFinalMatch)?;
                self.publication_marker()
                    .expect("a borrowed destination retains its marker")
                    .validate_fragment_heap_copy_destination(&destination, lease)
                    .map_err(|rejection| {
                        FragmentHeapCopyRejection::Admission(
                            FragmentHeapCopyAdmissionRejection::Binding(rejection),
                        )
                    })?;
                copy_faults.check(FragmentHeapCopyFaultPoint::BeforeSwap)?;
                let literal_area_admissions = Self::reserve_literal_area_admissions(&sources)?;
                return Ok(Some((None, outputs, literal_area_admissions)));
            }
            let mut plans = Vec::new();
            plans
                .try_reserve_exact(sources.len())
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            let mut next_direct = source.descriptor.young_len;
            let mut next_descriptor = source.descriptor.cold_len;
            let mut root_count = 0usize;
            for (index, fragment) in sources.iter().enumerate() {
                fragment
                    .prepare_literal_area_admissions(Some(&sources[..index]))
                    .map_err(FragmentHeapCopyRejection::from)?;
                faults.check(OwnedTermImportBatchFaultPoint::BeforeSourceAdmission(
                    index + 1,
                ))?;
                let Some(plan) = FragmentCopyPlan::prepare_qualified_direct_charging(
                    fragment,
                    next_direct,
                    next_descriptor,
                    &copy_faults,
                    &source,
                    &lease.vm_identity_domain(),
                    (!plans.is_empty()).then_some((&sources[..index], &plans)),
                    first_resident_miss
                        .filter(|(source_index, _)| *source_index == index)
                        .map(|(_, root)| root),
                    &mut charge,
                )?
                else {
                    return Ok(None);
                };
                if plan.descriptor_inputs.iter().any(|input| !match input {
                    Some(PreparedFragmentDescriptor::Fun(fun)) => {
                        fun.carrier == FunCarrier::GlobalExport
                            && fun.source_children.is_empty()
                            && fun.destination_children.is_empty()
                    }
                    Some(PreparedFragmentDescriptor::Resident(
                        ResidentDescriptorInput::LiteralArea(_),
                    )) => true,
                    _ => false,
                }) || plan.binary_inputs.iter().any(|input| {
                    matches!(
                        input,
                        Some(fragment_copy::PreparedFragmentBinary::Leased { .. })
                    )
                }) || plan.direct_starts.len() != plan.direct_words
                    || plan.objects().iter().any(|object| {
                        object.reused.is_none()
                            && (object.binary_lease_slot.is_some()
                                || !matches!(
                                    (object.root.shape(), object.placement),
                                    (
                                        FragmentObjectShape::Pid,
                                        FragmentCopyPlacement::LocalPid { .. }
                                    ) | (
                                        FragmentObjectShape::Float | FragmentObjectShape::Ref,
                                        FragmentCopyPlacement::Direct {
                                            kind: DirectKind::Boxed,
                                            ..
                                        }
                                    ) | (
                                        FragmentObjectShape::Tuple,
                                        FragmentCopyPlacement::Direct {
                                            kind: DirectKind::Boxed,
                                            ..
                                        }
                                    ) | (
                                        FragmentObjectShape::Binary
                                            | FragmentObjectShape::BitBinary,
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
                                        FragmentCopyPlacement::Direct {
                                            kind: DirectKind::Boxed,
                                            ..
                                        }
                                    ) | (
                                        FragmentObjectShape::HamtMap,
                                        FragmentCopyPlacement::Direct {
                                            kind: DirectKind::Boxed,
                                            ..
                                        }
                                    ) | (
                                        FragmentObjectShape::Fun,
                                        FragmentCopyPlacement::Cold { .. }
                                    ) | (_, FragmentCopyPlacement::LiteralArea { .. })
                                ))
                    })
                {
                    return Ok(None);
                }
                next_direct = next_direct
                    .checked_add(plan.direct_words)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                next_descriptor = next_descriptor
                    .checked_add(plan.descriptor_inputs.len())
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                root_count = root_count
                    .checked_add(plan.exported().len())
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                plans.push(plan);
                faults.check(OwnedTermImportBatchFaultPoint::AfterSourcePlan(index + 1))?;
            }
            if next_direct > source.descriptor.young_capacity
                || !collection::direct_tail_fits(source.descriptor, next_direct)
            {
                return Ok(None);
            }
            let record_count = next_descriptor - source.descriptor.cold_len;
            let Some(record_plans) =
                Self::prepare_fragment_tail_record_layout(&source, &mut plans, record_count)?
            else {
                return Ok(None);
            };
            Self::assign_fragment_tail_record_layout(&source, &mut plans, &record_plans)?;
            let cold_end = Self::prepared_fragment_cold_len(&source, &record_plans)?;
            charge(
                record_plans
                    .iter()
                    .fold(0usize, |bytes, plan| {
                        bytes.saturating_add(plan.kind.layout().size())
                    })
                    .saturating_mul(128),
            );
            for index in source.descriptor.young_len..next_direct {
                if source
                    .start(DirectSpace::Young, index)
                    .map_err(map_fragment_relocation_rejection)?
                    != DirectStartShape::Vacant
                    || !matches!(
                        source
                            .word(DirectSpace::Young, index)
                            .map_err(map_fragment_relocation_rejection)?
                            .decode_control(),
                        Ok(ObjectStorageControl::Uninitialized)
                    )
                {
                    return Err(FragmentHeapCopyRejection::Destination);
                }
            }
            copy_faults.check(FragmentHeapCopyFaultPoint::AfterPlanning)?;
            faults.check(OwnedTermImportBatchFaultPoint::AfterCumulativeLayout)?;
            let (mut tail, starts, private_map_starts, exported) =
                Self::prepare_direct_fragment_tail(
                    &source,
                    &sources,
                    &plans,
                    &record_plans,
                    next_direct,
                    root_count,
                    &copy_faults,
                )?;
            for (output, role) in outputs.iter_mut().zip(roles.iter()) {
                if let PreparedModuleLiteralValueBatchRole::SharedRoot { source, root } = role {
                    let plan = plans
                        .get(*source)
                        .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                    if *root >= plan.exported().len() {
                        return Err(FragmentHeapCopyRejection::InvalidRoot);
                    }
                    let offset = plans[..*source]
                        .iter()
                        .map(|plan| plan.exported().len())
                        .sum::<usize>();
                    *output = *exported
                        .get(offset + *root)
                        .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                }
            }
            tail.records = Self::prepare_fragment_tail_records(
                &source,
                &mut plans,
                &record_plans,
                tail.placement,
                &copy_faults,
            )?;
            tail.prepare_literal_area_slots(&source)?;
            tail.cold_end = cold_end;
            copy_faults.check(FragmentHeapCopyFaultPoint::BeforeFinalMatch)?;
            self.publication_marker()
                .expect("a borrowed destination retains its marker")
                .validate_fragment_heap_copy_destination(&destination, lease)
                .map_err(|rejection| {
                    FragmentHeapCopyRejection::Admission(
                        FragmentHeapCopyAdmissionRejection::Binding(rejection),
                    )
                })?;
            copy_faults.check(FragmentHeapCopyFaultPoint::BeforeSwap)?;
            let literal_area_admissions = Self::reserve_literal_area_admissions(&sources)?;
            Ok(Some((
                Some((tail, starts, private_map_starts)),
                outputs,
                literal_area_admissions,
            )))
        })();
        match attempt {
            Ok(Some((publication, outputs, mut literal_area_admissions))) => {
                if let Some((tail, starts, private_map_starts)) = publication
                    && let Err((rejection, retirement_incident)) = self
                        .try_commit_prepared_term_tail(PreparedTermBuildTail {
                            placement: HeapObjectPlacement::Heap,
                            starts: PreparedTermTailStarts::Fragment {
                                shapes: &starts,
                                private_map_starts: &private_map_starts,
                            },
                            ..tail
                        })
                {
                    shared.extend(
                        sources
                            .into_iter()
                            .map(PreparedSharedModuleLiteralImport::from_nonmoving_copy_source),
                    );
                    let prepared = PreparedModuleLiteralValueBatch::from_nonmoving_parts(
                        roles,
                        shared.into_boxed_slice(),
                        source_vm,
                    );
                    return Err((
                        prepared,
                        RegionSetFragmentInstallFailure {
                            rejection: map_fragment_install_rejection(
                                map_fragment_relocation_rejection(rejection),
                            ),
                            retirement_incident,
                        },
                    ));
                }
                #[cfg(test)]
                if copy_faults.panics_on_source_retirement() {
                    arm_fragment_heap_copy_retire_panic_for_test();
                }
                Self::take_literal_area_admissions(&mut sources, &mut literal_area_admissions);
                let mut retirement_incident = false;
                for source in sources {
                    retirement_incident |= source.retire_contained();
                }
                Ok(Ok(RegionSetOwnedTermCohortInstallCommit {
                    rewritten_existing_roots: None,
                    exported_roots: outputs,
                    report: RegionSetFragmentInstallReport {
                        imported_allocation_words: 0,
                        exported_roots: roles.len(),
                        replacement_young_binary_words: binary_base.young_binary_words,
                        replacement_old_binary_words: binary_base.old_binary_words,
                        imported_young_binary_words: 0,
                        imported_young_binary_leases: 0,
                        placed_in_fragment: false,
                    },
                    fragment_span: None,
                    literal_area_admissions,
                    retirement_incident,
                }))
            }
            other => {
                shared.extend(
                    sources
                        .into_iter()
                        .map(PreparedSharedModuleLiteralImport::from_nonmoving_copy_source),
                );
                let prepared = PreparedModuleLiteralValueBatch::from_nonmoving_parts(
                    roles,
                    shared.into_boxed_slice(),
                    source_vm,
                );
                match other {
                    Ok(None) => Ok(Err(prepared)),
                    Err(rejection) => Err((
                        prepared,
                        RegionSetFragmentInstallFailure {
                            rejection: map_fragment_install_rejection(rejection),
                            retirement_incident: false,
                        },
                    )),
                    Ok(Some(_)) => unreachable!("the committed direct result was handled"),
                }
            }
        }
    }

    /// Attempt one ordinary owned inbox import without relocating resident roots.
    ///
    /// Complete canonical source discovery and exact destination tail admission
    /// precede publication. A shape or capacity miss retains the original batch
    /// for complete-root installation. No activated-literal qualification is used.
    ///
    /// # Errors
    ///
    /// Source preparation and prepublication copy refusals retain the original
    /// batch. Successful publication consumes it and contains backing retirement.
    ///
    /// # Panics
    ///
    /// Panics if `owned` no longer contains the original batch.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "source preparation and retained copy refusal remain distinct"
    )]
    pub fn try_install_same_vm_owned_term_import_batch<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        owned: &mut Option<Vec<OwnedTerm>>,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        binary_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<
        Result<Option<RegionSetOwnedTermCohortInstallCommit>, RegionSetFragmentInstallFailure>,
        OwnedTermImportBatchPreparationRejection<ResolveError>,
    > {
        self.try_install_same_vm_owned_term_import_batch_inner(
            lease,
            owned,
            resolve_atom,
            binary_base,
            OwnedTermImportBatchFaultSelector::default(),
        )
    }

    pub(super) fn try_install_same_vm_owned_term_import_batch_inner<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        owned: &mut Option<Vec<OwnedTerm>>,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        binary_base: RegionSetFragmentInstallVHeapBase,
        faults: OwnedTermImportBatchFaultSelector,
    ) -> Result<
        Result<Option<RegionSetOwnedTermCohortInstallCommit>, RegionSetFragmentInstallFailure>,
        OwnedTermImportBatchPreparationRejection<ResolveError>,
    > {
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch_borrowed(
            owned
                .as_ref()
                .expect("the original inbox batch remains owned"),
            resolve_atom,
        )?;
        Ok(self.try_install_prepared_owned_term_import_batch(
            lease,
            owned,
            prepared,
            binary_base,
            faults,
            None,
            None,
        ))
    }

    /// Attempt one ordinary owned inbox cohort without relocating resident roots.
    ///
    /// Inline-only cohorts (such as untagged `'DOWN'` with atom/small reason)
    /// resolve directly into `output_slots` with zero heap allocations. Compound
    /// cohorts prepare borrowed roles and install into the nonmoving Young tail,
    /// retaining `owned` untouched on any capacity or shape miss.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "source preparation and retained copy refusal remain distinct"
    )]
    pub fn try_install_same_vm_owned_term_cohort<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        owned: &mut Option<crate::OwnedTermCohort>,
        mut resolve_atom: impl AtomResolver<Error = ResolveError>,
        binary_base: RegionSetFragmentInstallVHeapBase,
        output_slots: &mut [ExecutionWord],
    ) -> Result<
        Result<
            Option<(
                RegionSetFragmentInstallReport,
                bool,
                Vec<ResidentLiteralAreaAdmission>,
            )>,
            RegionSetFragmentInstallFailure,
        >,
        OwnedTermImportBatchPreparationRejection<ResolveError>,
    > {
        let terms = owned
            .as_ref()
            .expect("the original inbox cohort remains owned")
            .as_slice();
        let terms_len = terms.len();
        if terms_len != output_slots.len() || terms_len > 4 {
            return Ok(Ok(None));
        }
        if terms.iter().all(|term| {
            matches!(
                term.storage,
                crate::execution_word::fragment_lifecycle::OwnedTermStorage::Inline(_)
            )
        }) {
            let mut staged = [ExecutionWord::nil(); 4];
            for (idx, term) in terms.iter().enumerate() {
                let crate::execution_word::fragment_lifecycle::OwnedTermStorage::Inline(value) =
                    &term.storage
                else {
                    unreachable!();
                };
                if let Some(small) = value.as_small() {
                    let Ok(word) = self.small_word(small) else {
                        return Ok(Err(RegionSetFragmentInstallFailure {
                            rejection: map_fragment_install_rejection(
                                FragmentHeapCopyRejection::Destination,
                            ),
                            retirement_incident: false,
                        }));
                    };
                    staged[idx] = word;
                } else if let Some(atom) = value.as_atom() {
                    let resolved = resolve_atom
                        .resolve(atom.clone())
                        .map_err(OwnedTermImportBatchPreparationRejection::AtomResolution)?;
                    if resolved.atom() != atom {
                        return Err(OwnedTermImportBatchPreparationRejection::AtomIdentityMismatch);
                    }
                    let word = ExecutionWord::atom(resolved.index())
                        .map_err(OwnedTermImportBatchPreparationRejection::AtomIndex)?;
                    staged[idx] = word;
                } else if value.is_empty_tuple() {
                    staged[idx] = ExecutionWord::empty_tuple();
                } else {
                    staged[idx] = self.nil_word();
                }
            }
            if let Err(rejection) = self.root_scan_identity(lease) {
                return Ok(Err(RegionSetFragmentInstallFailure {
                    rejection: RegionSetFragmentInstallRejection::TermDomain(rejection),
                    retirement_incident: false,
                }));
            }
            if self
                .core
                .as_deref()
                .is_none_or(|core| core.validate_geometry().is_err())
            {
                return Ok(Err(RegionSetFragmentInstallFailure {
                    rejection: map_fragment_install_rejection(
                        FragmentHeapCopyRejection::Destination,
                    ),
                    retirement_incident: false,
                }));
            }
            let original = owned
                .take()
                .expect("a successful inline cohort fit consumes the original cohort");
            let mut retirement_incident = false;
            if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(original);
            })) {
                retirement_incident = true;
                core::mem::forget(payload);
            }
            output_slots.copy_from_slice(&staged[..terms_len]);
            return Ok(Ok(Some((
                RegionSetFragmentInstallReport {
                    imported_allocation_words: 0,
                    exported_roots: terms_len,
                    replacement_young_binary_words: binary_base.young_binary_words,
                    replacement_old_binary_words: binary_base.old_binary_words,
                    imported_young_binary_words: 0,
                    imported_young_binary_leases: 0,
                    placed_in_fragment: false,
                },
                retirement_incident,
                Vec::new(),
            ))));
        }

        let prepared =
            OwnedTerm::prepare_same_vm_process_import_batch_borrowed(terms, resolve_atom)?;
        Ok(self
            .try_install_prepared_owned_term_import_batch(
                lease,
                owned,
                prepared,
                binary_base,
                OwnedTermImportBatchFaultSelector::default(),
                None,
                None,
            )
            .map(|opt| {
                opt.map(|commit| {
                    output_slots.copy_from_slice(&commit.exported_roots);
                    (
                        commit.report,
                        commit.retirement_incident,
                        commit.literal_area_admissions,
                    )
                })
            }))
    }

    /// Attempt an incoming Message copy in the original nonmoving tail.
    ///
    /// Message purpose survives an off-heap `None` fit. Unsupported shapes
    /// and activated literals keep the original batch for guarded copying.
    ///
    /// # Errors
    ///
    /// Source preparation and copy refusals preserve the original batch.
    ///
    /// # Panics
    ///
    /// Panics if `owned` no longer contains the original message roles.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "source preparation and retained copy refusal remain distinct"
    )]
    pub fn try_install_same_vm_incoming_message_batch<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        owned: &mut Option<Vec<OwnedTerm>>,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        allocation: Option<RegionSetIncomingMessageAllocation>,
        binary_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<
        Result<Option<RegionSetOwnedTermCohortInstallCommit>, RegionSetFragmentInstallFailure>,
        OwnedTermImportBatchPreparationRejection<ResolveError>,
    > {
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch_borrowed(
            owned
                .as_ref()
                .expect("the original message batch remains owned"),
            resolve_atom,
        )?
        .with_incoming_message_allocation(allocation);
        Ok(self.try_install_prepared_owned_term_import_batch(
            lease,
            owned,
            prepared,
            binary_base,
            OwnedTermImportBatchFaultSelector::default(),
            None,
            None,
        ))
    }

    /// Attempt the incoming message copy and reserve matched-fragment custody
    /// only after its exact source span is prepared and before publication.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "source preparation and copy refusal preserve distinct original errors"
    )]
    pub fn try_install_same_vm_incoming_message_batch_with_fragment_slot<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        owned: &mut Option<Vec<OwnedTerm>>,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        allocation: Option<RegionSetIncomingMessageAllocation>,
        binary_base: RegionSetFragmentInstallVHeapBase,
        mut reserve_fragment_slot: impl FnMut() -> Result<(), RegionSetTermBuildRejection>,
    ) -> Result<
        Result<Option<RegionSetOwnedTermCohortInstallCommit>, RegionSetFragmentInstallFailure>,
        OwnedTermImportBatchPreparationRejection<ResolveError>,
    > {
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch_borrowed(
            owned
                .as_ref()
                .expect("the original message batch remains owned"),
            resolve_atom,
        )?
        .with_incoming_message_allocation(allocation);
        Ok(self.try_install_prepared_owned_term_import_batch(
            lease,
            owned,
            prepared,
            binary_base,
            OwnedTermImportBatchFaultSelector::default(),
            Some(&mut reserve_fragment_slot),
            None,
        ))
    }

    /// Copy one incoming message while reporting each checked internal
    /// reference encountered by the same semantic discovery walk.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "source preparation and copy refusal preserve distinct original errors"
    )]
    #[allow(
        clippy::too_many_arguments,
        reason = "incoming-message admission keeps source, root, placement, and callbacks explicit"
    )]
    pub fn try_install_same_vm_incoming_message_batch_with_fragment_slot_and_ref_events<
        ResolveError,
    >(
        &mut self,
        lease: &SchedulerTermLease,
        owned: &mut Option<Vec<OwnedTerm>>,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        allocation: Option<RegionSetIncomingMessageAllocation>,
        binary_base: RegionSetFragmentInstallVHeapBase,
        mut reserve_fragment_slot: impl FnMut() -> Result<(), RegionSetTermBuildRejection>,
        ref_event: &mut dyn FnMut([u32; 3]),
    ) -> Result<
        Result<Option<RegionSetOwnedTermCohortInstallCommit>, RegionSetFragmentInstallFailure>,
        OwnedTermImportBatchPreparationRejection<ResolveError>,
    > {
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch_borrowed(
            owned
                .as_ref()
                .expect("the original message batch remains owned"),
            resolve_atom,
        )?
        .with_incoming_message_allocation(allocation);
        Ok(self.try_install_prepared_owned_term_import_batch(
            lease,
            owned,
            prepared,
            binary_base,
            OwnedTermImportBatchFaultSelector::default(),
            Some(&mut reserve_fragment_slot),
            Some(ref_event),
        ))
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one batch transfer preserves original roots and independent publication callbacks"
    )]
    fn try_install_prepared_owned_term_import_batch<C>(
        &mut self,
        lease: &SchedulerTermLease,
        owned: &mut Option<C>,
        prepared: PreparedOwnedTermImportBatch,
        binary_base: RegionSetFragmentInstallVHeapBase,
        faults: OwnedTermImportBatchFaultSelector,
        mut reserve_fragment_slot: Option<
            &mut dyn FnMut() -> Result<(), RegionSetTermBuildRejection>,
        >,
        mut ref_events: Option<&mut dyn FnMut([u32; 3])>,
    ) -> Result<Option<RegionSetOwnedTermCohortInstallCommit>, RegionSetFragmentInstallFailure>
    {
        fn reject_pretransit_sources(
            shared: Box<[PreparedSharedOwnedTermImport]>,
            rejection: FragmentHeapCopyRejection,
        ) -> RegionSetFragmentInstallFailure {
            let mut retirement_incident = false;
            for source in shared.into_vec() {
                retirement_incident |= source.retire_contained();
            }
            RegionSetFragmentInstallFailure {
                rejection: map_fragment_install_rejection(rejection),
                retirement_incident,
            }
        }

        let prepared = match prepared.materialize_store_sources(lease) {
            Ok(prepared) => prepared,
            Err((prepared, rejection)) => {
                let (_, shared) = prepared.into_import_parts();
                return Err(reject_pretransit_sources(
                    shared,
                    map_store_materialization_rejection(rejection),
                ));
            }
        };
        let incoming_message_copy = prepared.incoming_message_copy;
        let (roles, shared) = prepared.into_import_parts();
        let mut sources = Vec::new();
        if sources.try_reserve_exact(shared.len()).is_err() {
            return Err(RegionSetFragmentInstallFailure {
                rejection: map_fragment_install_rejection(FragmentHeapCopyRejection::Allocation),
                retirement_incident: false,
            });
        }
        sources.extend(
            shared
                .into_vec()
                .into_iter()
                .map(PreparedSharedOwnedTermImport::into_nonmoving_copy_source),
        );
        let copy_faults = faults.copy_selector();
        let attempt = (|| {
            self.root_scan_identity(lease)
                .map_err(FragmentHeapCopyRejection::TermDomain)?;
            copy_faults.check(FragmentHeapCopyFaultPoint::BeforePlanning)?;
            faults.check(OwnedTermImportBatchFaultPoint::BeforeOutputScratch)?;
            let mut outputs = Vec::new();
            outputs
                .try_reserve_exact(roles.len())
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            for role in &roles {
                outputs.push(
                    match role {
                        PreparedOwnedTermImportRole::Inline(DetachedInlineTerm::Small(value)) => {
                            self.small_word(*value)
                        }
                        PreparedOwnedTermImportRole::Inline(DetachedInlineTerm::Atom(atom)) => {
                            self.atom_word(atom)
                        }
                        PreparedOwnedTermImportRole::Inline(DetachedInlineTerm::EmptyTuple) => {
                            Ok(ExecutionWord::empty_tuple())
                        }
                        PreparedOwnedTermImportRole::Inline(DetachedInlineTerm::Nil)
                        | PreparedOwnedTermImportRole::SharedRoot { .. } => Ok(self.nil_word()),
                    }
                    .map_err(|_| FragmentHeapCopyRejection::Destination)?,
                );
            }
            let mut outputs = finish_exact_box(outputs, roles.len())
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            let (destination, _binding) = self
                .begin_fragment_heap_copy(lease)
                .map_err(FragmentHeapCopyRejection::TermDomain)?;
            let source = LiveB5Source::open_region_set_detach(self)
                .map_err(map_fragment_relocation_rejection)?;
            let mut plans = Vec::new();
            plans
                .try_reserve_exact(sources.len())
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            let mut next_direct = source.descriptor.young_len;
            let mut next_descriptor = source.descriptor.cold_len;
            let mut root_count = 0usize;
            let mut imported_allocation_words = 0usize;
            for (index, fragment) in sources.iter().enumerate() {
                fragment
                    .prepare_literal_area_admissions(Some(&sources[..index]))
                    .map_err(FragmentHeapCopyRejection::from)?;
                faults.check(OwnedTermImportBatchFaultPoint::BeforeSourceAdmission(
                    index + 1,
                ))?;
                if !fragment.vm().same_vm(&lease.vm_identity_domain()) {
                    return Err(FragmentHeapCopyRejection::Admission(
                        FragmentHeapCopyAdmissionRejection::SourceVmMismatch,
                    ));
                }
                if incoming_message_copy.is_some()
                    && (fragment.borrowed_literal_source_origin().is_some()
                        || !fragment.detached_module_literal_origins().is_empty())
                {
                    return Ok(None);
                }
                let payload_ordinal = incoming_message_copy.and_then(|message| {
                    message
                        .payload
                        .and_then(|(source, root)| (source == index).then_some(root))
                });
                let payload_root = payload_ordinal
                    .map(|root| {
                        fragment
                            .resolve_root(root)
                            .map_err(|_| FragmentHeapCopyRejection::InvalidRoot)
                    })
                    .transpose()?;
                let mut plan = FragmentCopyPlan::prepare_qualified_with_ref_events(
                    fragment,
                    next_direct,
                    next_descriptor,
                    &copy_faults,
                    &source,
                    &lease.vm_identity_domain(),
                    false,
                    (!plans.is_empty()).then_some((&sources[..index], &plans)),
                    payload_root,
                    if payload_root.is_some() {
                        ref_events.take()
                    } else {
                        None
                    },
                    None,
                )?;
                if incoming_message_copy.is_some()
                    && !plan.expand_direct_message_occurrences(
                        fragment,
                        next_direct,
                        next_descriptor,
                        payload_ordinal,
                        false,
                    )?
                {
                    return Ok(None);
                }
                if plan.descriptor_inputs.iter().any(|input| !match input {
                    Some(PreparedFragmentDescriptor::Fun(fun)) => {
                        fun.carrier == FunCarrier::GlobalExport
                            && fun.source_children.is_empty()
                            && fun.destination_children.is_empty()
                    }
                    Some(PreparedFragmentDescriptor::Resident(
                        ResidentDescriptorInput::Pid(_) | ResidentDescriptorInput::Ref(_),
                    )) => true,
                    Some(PreparedFragmentDescriptor::Resident(
                        ResidentDescriptorInput::BinaryLease(record),
                    )) => !record.writable_active,
                    _ => false,
                }) || plan.direct_starts.len() != plan.direct_words
                    || plan
                        .objects()
                        .iter()
                        .enumerate()
                        .any(|(object_index, object)| {
                            if object.reused.is_some() {
                                return false;
                            }
                            if matches!(
                                object.root.shape(),
                                FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
                            ) {
                                if !matches!(
                                    object.placement,
                                    FragmentCopyPlacement::Direct {
                                        kind: DirectKind::Boxed,
                                        ..
                                    }
                                ) {
                                    return true;
                                }
                                return !match plan.binary_inputs.get(object_index) {
                                    Some(Some(fragment_copy::PreparedFragmentBinary::Inline {
                                        ..
                                    })) => {
                                        object.binary_lease_slot.is_none()
                                            && !object.initializes_binary_lease
                                    }
                                    Some(Some(fragment_copy::PreparedFragmentBinary::Leased {
                                        ..
                                    })) => object.binary_lease_slot.is_some(),
                                    _ => false,
                                };
                            }
                            object.binary_lease_slot.is_some()
                                || object.initializes_binary_lease
                                || !matches!(
                                    (object.root.shape(), object.placement),
                                    (
                                        FragmentObjectShape::Pid,
                                        FragmentCopyPlacement::LocalPid { .. }
                                    ) | (
                                        FragmentObjectShape::Float | FragmentObjectShape::Ref,
                                        FragmentCopyPlacement::Direct {
                                            kind: DirectKind::Boxed,
                                            ..
                                        }
                                    ) | (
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
                                        FragmentCopyPlacement::Direct {
                                            kind: DirectKind::Boxed,
                                            ..
                                        }
                                    ) | (
                                        FragmentObjectShape::HamtMap,
                                        FragmentCopyPlacement::Direct {
                                            kind: DirectKind::Boxed,
                                            ..
                                        }
                                    ) | (
                                        FragmentObjectShape::Fun
                                            | FragmentObjectShape::Pid
                                            | FragmentObjectShape::Ref,
                                        FragmentCopyPlacement::Cold { .. }
                                    )
                                )
                        })
                {
                    return Ok(None);
                }
                next_direct = next_direct
                    .checked_add(plan.direct_words)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                next_descriptor = next_descriptor
                    .checked_add(plan.descriptor_inputs.len())
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                root_count = root_count
                    .checked_add(plan.exported().len())
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                imported_allocation_words = imported_allocation_words
                    .checked_add(plan.imported_allocation_words)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                plans.push(plan);
                faults.check(OwnedTermImportBatchFaultPoint::AfterSourcePlan(index + 1))?;
            }
            if next_direct > source.descriptor.young_capacity
                || !collection::direct_tail_fits(source.descriptor, next_direct)
            {
                return Ok(None);
            }
            let record_count = next_descriptor - source.descriptor.cold_len;
            let Some(record_plans) =
                Self::prepare_fragment_tail_record_layout(&source, &mut plans, record_count)?
            else {
                return Ok(None);
            };
            Self::assign_fragment_tail_record_layout(&source, &mut plans, &record_plans)?;
            let cold_end = Self::prepared_fragment_cold_len(&source, &record_plans)?;
            for index in source.descriptor.young_len..next_direct {
                if source
                    .start(DirectSpace::Young, index)
                    .map_err(map_fragment_relocation_rejection)?
                    != DirectStartShape::Vacant
                    || !matches!(
                        source
                            .word(DirectSpace::Young, index)
                            .map_err(map_fragment_relocation_rejection)?
                            .decode_control(),
                        Ok(ObjectStorageControl::Uninitialized)
                    )
                {
                    return Err(FragmentHeapCopyRejection::Destination);
                }
            }
            copy_faults.check(FragmentHeapCopyFaultPoint::AfterPlanning)?;
            faults.check(OwnedTermImportBatchFaultPoint::AfterCumulativeLayout)?;
            let (mut tail, starts, private_map_starts, exported) =
                Self::prepare_direct_fragment_tail(
                    &source,
                    &sources,
                    &plans,
                    &record_plans,
                    next_direct,
                    root_count,
                    &copy_faults,
                )?;
            if let Some(message) = incoming_message_copy {
                tail.placement =
                    message
                        .allocation
                        .map_or(HeapObjectPlacement::Fragment, |allocation| {
                            let copied_words = plans.iter().try_fold(0_usize, |words, plan| {
                                words.checked_add(plan.direct_message_copy_words()?)
                            });
                            allocation.placement(copied_words)
                        });
            }
            for (output, role) in outputs.iter_mut().zip(roles.iter()) {
                if let PreparedOwnedTermImportRole::SharedRoot { source, root } = role {
                    let plan = plans
                        .get(*source)
                        .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                    if *root >= plan.exported().len() {
                        return Err(FragmentHeapCopyRejection::InvalidRoot);
                    }
                    let offset = plans[..*source]
                        .iter()
                        .map(|plan| plan.exported().len())
                        .sum::<usize>();
                    *output = *exported
                        .get(offset + *root)
                        .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                }
            }
            tail.records = Self::prepare_fragment_tail_records(
                &source,
                &mut plans,
                &record_plans,
                tail.placement,
                &copy_faults,
            )?;
            let (imported_binary_vheap, replacement_young_binary_words) =
                Self::precompute_fragment_tail_binary_vheap(&tail.records, binary_base)?;
            tail.prepare_literal_area_slots(&source)?;
            tail.cold_end = cold_end;
            let fragment_span = if tail.placement == HeapObjectPlacement::Fragment
                && (tail.young_end > tail.descriptor.young_len || !tail.records.is_empty())
            {
                let mut cold_loci = BuildVec::new_in(capture_allocator());
                cold_loci
                    .try_reserve_exact(tail.records.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                if !has_exact_build_capacity(&cold_loci, tail.records.len()) {
                    return Err(FragmentHeapCopyRejection::Allocation);
                }
                cold_loci.extend(
                    tail.records
                        .iter()
                        .map(|(record, _, slot)| (record.index, slot.generation)),
                );
                let cold_loci = finish_exact_build_box(cold_loci, tail.records.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                Some(
                    RegionSetLiteralAreaFragmentSpan::from_committed_tail(
                        source.marker().generation(),
                        source.core.layout_generation,
                        tail.descriptor.young_len,
                        tail.young_end,
                        cold_loci,
                    )
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?,
                )
            } else {
                None
            };
            copy_faults.check(FragmentHeapCopyFaultPoint::BeforeFinalMatch)?;
            self.publication_marker()
                .expect("a borrowed destination retains its marker")
                .validate_fragment_heap_copy_destination(&destination, lease)
                .map_err(|rejection| {
                    FragmentHeapCopyRejection::Admission(
                        FragmentHeapCopyAdmissionRejection::Binding(rejection),
                    )
                })?;
            copy_faults.check(FragmentHeapCopyFaultPoint::BeforeSwap)?;
            if fragment_span.is_some()
                && let Some(reserve_fragment_slot) = reserve_fragment_slot.as_deref_mut()
            {
                reserve_fragment_slot().map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            }
            let literal_area_admissions = Self::reserve_literal_area_admissions(&sources)?;
            Ok(Some((
                tail,
                fragment_span,
                starts,
                private_map_starts,
                outputs,
                imported_allocation_words,
                root_count,
                literal_area_admissions,
                imported_binary_vheap,
                replacement_young_binary_words,
            )))
        })();
        match attempt {
            Ok(Some((
                tail,
                fragment_span,
                starts,
                private_map_starts,
                outputs,
                imported_allocation_words,
                root_count,
                mut literal_area_admissions,
                imported_binary_vheap,
                replacement_young_binary_words,
            ))) => {
                let tail = PreparedTermBuildTail {
                    starts: PreparedTermTailStarts::Fragment {
                        shapes: &starts,
                        private_map_starts: &private_map_starts,
                    },
                    ..tail
                };
                let placement = tail.placement;
                self.commit_prepared_term_tail(tail);
                // Keep original roles live until publication succeeds. Their
                // drops remain contained with the prepared source retirement.
                let mut retirement_incident = false;
                let original = owned
                    .take()
                    .expect("a successful fit consumes the original batch");
                Self::take_literal_area_admissions(&mut sources, &mut literal_area_admissions);
                if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    drop(original);
                })) {
                    retirement_incident = true;
                    core::mem::forget(payload);
                }
                for source in sources {
                    retirement_incident |= source.retire_contained();
                }
                Ok(Some(RegionSetOwnedTermCohortInstallCommit {
                    rewritten_existing_roots: None,
                    exported_roots: outputs,
                    report: RegionSetFragmentInstallReport {
                        imported_allocation_words,
                        exported_roots: root_count,
                        replacement_young_binary_words,
                        replacement_old_binary_words: binary_base.old_binary_words,
                        imported_young_binary_words: imported_binary_vheap.young_words,
                        imported_young_binary_leases: imported_binary_vheap.young_leases,
                        placed_in_fragment: matches!(placement, HeapObjectPlacement::Fragment)
                            && imported_allocation_words > 0,
                    },
                    fragment_span,
                    literal_area_admissions,
                    retirement_incident,
                }))
            }
            Ok(None) => Ok(None),
            Err(rejection) => Err(RegionSetFragmentInstallFailure {
                rejection: map_fragment_install_rejection(rejection),
                retirement_incident: false,
            }),
        }
    }

    /// Import one ordered activated-module value batch atomically.
    ///
    /// Exact activated backings enter the existing multi-source Fragment
    /// transaction. Repeated roles over one selected public root reuse its
    /// destination word, while equal values at distinct public loci retain
    /// distinct destination identities.
    #[doc(hidden)]
    pub fn install_prepared_same_vm_module_literal_batch(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        prepared: PreparedModuleLiteralValueBatch,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<RegionSetOwnedTermCohortInstallCommit, RegionSetFragmentInstallFailure> {
        self.install_prepared_same_vm_module_literal_batch_inner(
            lease,
            existing_roots,
            prepared,
            binary_vheap_base,
            OwnedTermImportBatchFaultSelector::default(),
        )
    }

    #[cfg(test)]
    pub(super) fn install_prepared_same_vm_module_literal_batch_with_fault(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        prepared: PreparedModuleLiteralValueBatch,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        fault: OwnedTermImportBatchFaultPoint,
    ) -> Result<RegionSetOwnedTermCohortInstallCommit, RegionSetFragmentInstallFailure> {
        self.install_prepared_same_vm_module_literal_batch_inner(
            lease,
            existing_roots,
            prepared,
            binary_vheap_base,
            OwnedTermImportBatchFaultSelector::selected(fault),
        )
    }

    #[allow(
        clippy::unnecessary_fold,
        reason = "every prepared source must retire before transaction rejection returns"
    )]
    pub(super) fn install_prepared_same_vm_module_literal_batch_inner(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        prepared: PreparedModuleLiteralValueBatch,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        faults: OwnedTermImportBatchFaultSelector,
    ) -> Result<RegionSetOwnedTermCohortInstallCommit, RegionSetFragmentInstallFailure> {
        fn reject_sources(
            sources: Box<[PreparedSharedModuleLiteralImport]>,
            rejection: FragmentHeapCopyRejection,
        ) -> RegionSetFragmentInstallFailure {
            let retirement_incident = sources
                .into_vec()
                .into_iter()
                .fold(false, |incident, source| {
                    source.retire_contained() || incident
                });
            RegionSetFragmentInstallFailure {
                rejection: map_fragment_install_rejection(rejection),
                retirement_incident,
            }
        }

        let source_matches = prepared.matches_source_lease(lease);
        let (roles, shared) = prepared.into_module_literal_batch_parts();
        if !source_matches {
            return Err(reject_sources(
                shared,
                FragmentHeapCopyRejection::Admission(
                    FragmentHeapCopyAdmissionRejection::SourceVmMismatch,
                ),
            ));
        }
        if let Err(rejection) = self.root_scan_identity(lease) {
            return Err(reject_sources(
                shared,
                FragmentHeapCopyRejection::TermDomain(rejection),
            ));
        }
        let mut shared = Some(shared);
        if let Err(rejection) = faults.check(OwnedTermImportBatchFaultPoint::BeforeOutputScratch) {
            return Err(reject_sources(
                shared.take().expect("prepared sources remain live"),
                rejection,
            ));
        }
        let mut outputs =
            self.prepare_module_literal_batch_outputs(&roles)
                .map_err(|rejection| {
                    reject_sources(
                        shared.take().expect("prepared sources remain live"),
                        rejection,
                    )
                })?;
        if shared
            .as_ref()
            .expect("prepared sources remain live")
            .is_empty()
        {
            drop(shared.take());
            return Ok(RegionSetOwnedTermCohortInstallCommit {
                rewritten_existing_roots: None,
                exported_roots: outputs,
                report: RegionSetFragmentInstallReport {
                    imported_allocation_words: 0,
                    exported_roots: 0,
                    replacement_young_binary_words: binary_vheap_base.young_binary_words,
                    replacement_old_binary_words: binary_vheap_base.old_binary_words,
                    imported_young_binary_words: 0,
                    imported_young_binary_leases: 0,
                    placed_in_fragment: false,
                },
                fragment_span: None,
                literal_area_admissions: Vec::new(),
                retirement_incident: false,
            });
        }

        let selected_root_count = shared
            .as_ref()
            .expect("prepared sources remain live")
            .iter()
            .try_fold(0usize, |total, source| {
                total.checked_add(source.root_count())
            })
            .ok_or_else(|| {
                reject_sources(
                    shared.take().expect("prepared sources remain live"),
                    FragmentHeapCopyRejection::Capacity,
                )
            })?;
        let source_count = shared.as_ref().expect("prepared sources remain live").len();
        if let Err(rejection) =
            faults.check(OwnedTermImportBatchFaultPoint::BeforeSourceTransitScratch)
        {
            return Err(reject_sources(
                shared.take().expect("prepared sources remain live"),
                rejection,
            ));
        }
        let mut transits = Vec::<FragmentHeapCopyTransit>::new();
        if transits.try_reserve_exact(source_count).is_err()
            || !has_exact_capacity(&transits, source_count)
        {
            return Err(reject_sources(
                shared.take().expect("prepared sources remain live"),
                FragmentHeapCopyRejection::Allocation,
            ));
        }
        let mut remaining_sources = shared
            .take()
            .expect("prepared sources enter transit once")
            .into_vec()
            .into_iter();
        let mut source_ordinal = 0usize;
        while let Some(source) = remaining_sources.next() {
            source_ordinal = source_ordinal
                .checked_add(1)
                .expect("prepared source count remains bounded");
            if let Err(rejection) = faults.check(
                OwnedTermImportBatchFaultPoint::BeforeSourceAdmission(source_ordinal),
            ) {
                let current_incident = source.retire_contained();
                let previous_incident = transits.drain(..).fold(false, |incident, transit| {
                    transit.retire_contained() || incident
                });
                let remaining_incident = remaining_sources.fold(false, |incident, remaining| {
                    remaining.retire_contained() || incident
                });
                return Err(RegionSetFragmentInstallFailure {
                    rejection: map_fragment_install_rejection(rejection),
                    retirement_incident: current_incident
                        || previous_incident
                        || remaining_incident,
                });
            }
            let (_, binding) = match self.begin_fragment_heap_copy(lease) {
                Ok(pair) => pair,
                Err(rejection) => {
                    let terminal = source.reject_heap_copy_destination(rejection);
                    let previous_incident = transits.drain(..).fold(false, |incident, transit| {
                        transit.retire_contained() || incident
                    });
                    let remaining_incident =
                        remaining_sources.fold(false, |incident, remaining| {
                            let terminal = remaining.reject_heap_copy_destination(rejection);
                            terminal.retirement_panicked || incident
                        });
                    return Err(RegionSetFragmentInstallFailure {
                        rejection: RegionSetFragmentInstallRejection::TermDomain(rejection),
                        retirement_incident: terminal.retirement_panicked
                            || previous_incident
                            || remaining_incident,
                    });
                }
            };
            transits.push(source.into_import_heap_copy_transit(binding));
        }

        let identity = match self.root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(rejection) => {
                let retirement_incident = transits.into_iter().fold(false, |incident, transit| {
                    transit.retire_contained() || incident
                });
                return Err(RegionSetFragmentInstallFailure {
                    rejection: RegionSetFragmentInstallRejection::TermDomain(rejection),
                    retirement_incident,
                });
            }
        };
        for (index, root) in existing_roots.iter().copied().enumerate() {
            if let Err(rejection) = self.shallow_validate_root_word(&identity, root) {
                let retirement_incident = transits.into_iter().fold(false, |incident, transit| {
                    transit.retire_contained() || incident
                });
                return Err(RegionSetFragmentInstallFailure {
                    rejection: RegionSetFragmentInstallRejection::Root { index, rejection },
                    retirement_incident,
                });
            }
        }
        self.with_owned(|owner| {
            match owner.install_multi_fragment_copy_with_output(
                lease,
                existing_roots,
                transits,
                MultiFragmentOutputPlan::ExportSelectedRoots {
                    expected: selected_root_count,
                    incoming_message_copy: None,
                },
                binary_vheap_base,
                &faults,
            ) {
                Ok(success) => {
                    for (output, role) in outputs.iter_mut().zip(roles.iter()) {
                        if let PreparedModuleLiteralValueBatchRole::SharedRoot { source, root } =
                            role
                        {
                            let mut preceding = 0usize;
                            for (index, source_root_count) in
                                success.source_root_counts.iter().copied().enumerate()
                            {
                                if index == *source {
                                    preceding = preceding
                                        .checked_add(*root)
                                        .expect("prepared role ordinal remains bounded");
                                    break;
                                }
                                preceding = preceding
                                    .checked_add(source_root_count)
                                    .expect("prepared source root total remains bounded");
                            }
                            *output = success.exported_roots[preceding];
                        }
                    }
                    let result = Ok(RegionSetOwnedTermCohortInstallCommit {
                        rewritten_existing_roots: Some(success.existing_roots),
                        exported_roots: outputs,
                        report: RegionSetFragmentInstallReport {
                            imported_allocation_words: success.imported_allocation_words,
                            exported_roots: selected_root_count,
                            replacement_young_binary_words: success.replacement_young_binary_words,
                            replacement_old_binary_words: success.replacement_old_binary_words,
                            imported_young_binary_words: success.imported_binary_vheap.young_words,
                            imported_young_binary_leases: success
                                .imported_binary_vheap
                                .young_leases,
                            placed_in_fragment: success.placed_in_fragment,
                        },
                        fragment_span: None,
                        literal_area_admissions: success.literal_area_admissions,
                        retirement_incident: success.retirement_incident.is_some(),
                    });
                    (success.owner, result)
                }
                Err(failure) => {
                    let result = Err(RegionSetFragmentInstallFailure {
                        rejection: map_fragment_install_rejection(failure.rejection),
                        retirement_incident: failure.retirement_incident.is_some(),
                    });
                    (failure.owner, result)
                }
            }
        })
    }

    /// Import activated literal roles and construct their enclosing result in
    /// one atomic stopped RegionSet installation.
    ///
    /// The prepared builder's local roots name the ordered literal roles.
    /// Neither those roots nor any intermediate imported value is published
    /// independently of the enclosing result.
    #[doc(hidden)]
    pub fn install_prepared_same_vm_module_literal_term_build(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        prepared: PreparedModuleLiteralTermBuild,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<RegionSetImportedTermBuildCommit, RegionSetFragmentInstallFailure> {
        self.install_prepared_imported_term_build_inner(
            lease,
            existing_roots,
            prepared.into_imported(),
            binary_vheap_base,
            OwnedTermImportBatchFaultSelector::default(),
            None,
            None,
            false,
            None,
        )
    }

    #[cfg(test)]
    pub(super) fn install_prepared_same_vm_module_literal_term_build_with_fault(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        prepared: PreparedModuleLiteralTermBuild,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        fault: OwnedTermImportBatchFaultPoint,
    ) -> Result<RegionSetImportedTermBuildCommit, RegionSetFragmentInstallFailure> {
        self.install_prepared_imported_term_build_inner(
            lease,
            existing_roots,
            prepared.into_imported(),
            binary_vheap_base,
            OwnedTermImportBatchFaultSelector::selected(fault),
            None,
            None,
            false,
            None,
        )
    }

    /// Import OwnedTerm roles and construct their enclosing result in one
    /// atomic stopped RegionSet installation.
    ///
    /// The prepared builder's local roots name the ordered owned roles. No
    /// imported role is published independently of the enclosing result.
    #[doc(hidden)]
    pub fn install_prepared_same_vm_owned_term_term_build(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        prepared: PreparedOwnedTermTermBuild,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<RegionSetImportedTermBuildCommit, RegionSetFragmentInstallFailure> {
        self.install_prepared_same_vm_owned_term_term_build_with_flat_merge_refresh(
            lease,
            existing_roots,
            prepared,
            binary_vheap_base,
            None,
        )
    }

    /// Preserve an interrupted Flat merge through this actual fused import
    /// and enclosing-build publication.
    ///
    /// # Errors
    /// Rejects changed original sources or import/build refusal before commit.
    #[doc(hidden)]
    pub fn install_prepared_same_vm_owned_term_term_build_with_flat_merge_refresh(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        prepared: PreparedOwnedTermTermBuild,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
    ) -> Result<RegionSetImportedTermBuildCommit, RegionSetFragmentInstallFailure> {
        self.install_prepared_imported_term_build_inner(
            lease,
            existing_roots,
            prepared.into_imported(),
            binary_vheap_base,
            OwnedTermImportBatchFaultSelector::default(),
            None,
            None,
            false,
            flat_merge,
        )
    }

    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "the original commit retains independent root, reservation, event and merge loans"
    )]
    pub fn install_prepared_message_owned_term_term_build(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        prepared: PreparedOwnedTermTermBuild,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        reserve_fragment_slot: &mut dyn FnMut() -> Result<(), RegionSetTermBuildRejection>,
        ref_events: Option<&mut dyn FnMut([u32; 3])>,
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
    ) -> Result<RegionSetImportedTermBuildCommit, RegionSetFragmentInstallFailure> {
        self.install_prepared_imported_term_build_inner(
            lease,
            existing_roots,
            prepared.into_imported(),
            binary_vheap_base,
            OwnedTermImportBatchFaultSelector::default(),
            Some(reserve_fragment_slot),
            ref_events,
            false,
            flat_merge,
        )
    }

    /// Visit only the payload of an ordinary deferred aggregate before the
    /// fused owned import and enclosing build commits.
    #[doc(hidden)]
    pub fn install_prepared_tuple_payload_owned_term_term_build(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        prepared: PreparedOwnedTermTermBuild,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        ref_events: &mut dyn FnMut([u32; 3]),
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
    ) -> Result<RegionSetImportedTermBuildCommit, RegionSetFragmentInstallFailure> {
        self.install_prepared_imported_term_build_inner(
            lease,
            existing_roots,
            prepared.into_imported(),
            binary_vheap_base,
            OwnedTermImportBatchFaultSelector::default(),
            None,
            Some(ref_events),
            true,
            flat_merge,
        )
    }

    #[cfg(test)]
    pub(super) fn install_prepared_same_vm_owned_term_term_build_with_fault(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        prepared: PreparedOwnedTermTermBuild,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        fault: OwnedTermImportBatchFaultPoint,
    ) -> Result<RegionSetImportedTermBuildCommit, RegionSetFragmentInstallFailure> {
        self.install_prepared_imported_term_build_inner(
            lease,
            existing_roots,
            prepared.into_imported(),
            binary_vheap_base,
            OwnedTermImportBatchFaultSelector::selected(fault),
            None,
            None,
            false,
            None,
        )
    }

    #[allow(
        clippy::unnecessary_fold,
        reason = "every imported source must retire before a rejected fused transaction returns"
    )]
    #[allow(
        clippy::too_many_arguments,
        reason = "one imported build commit keeps its owner, roots, and publication callbacks explicit"
    )]
    fn install_prepared_imported_term_build_inner(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        prepared: PreparedImportedTermBuild,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        faults: OwnedTermImportBatchFaultSelector,
        reserve_fragment_slot: Option<&mut dyn FnMut() -> Result<(), RegionSetTermBuildRejection>>,
        ref_events: Option<&mut dyn FnMut([u32; 3])>,
        first_tuple_child: bool,
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
    ) -> Result<RegionSetImportedTermBuildCommit, RegionSetFragmentInstallFailure> {
        fn reject_sources(
            sources: Box<[PreparedImportedTermBuildSource]>,
            rejection: FragmentHeapCopyRejection,
        ) -> RegionSetFragmentInstallFailure {
            let retirement_incident = sources
                .into_vec()
                .into_iter()
                .fold(false, |incident, source| {
                    source.retire_contained() || incident
                });
            RegionSetFragmentInstallFailure {
                rejection: map_fragment_install_rejection(rejection),
                retirement_incident,
            }
        }

        let PreparedImportedTermBuild {
            roles,
            mut shared,
            plan,
        } = prepared;
        if let Some(refresh) = &flat_merge {
            let valid = self
                .root_scan_identity(lease)
                .ok()
                .is_some_and(|identity| refresh.validate(self, &identity, &existing_roots).is_ok());
            if !valid {
                return Err(reject_sources(
                    shared,
                    FragmentHeapCopyRejection::Destination,
                ));
            }
        }
        let plan = match plan.recipe {
            PreparedTermBuildRecipe::Graph(graph) => graph,
            PreparedTermBuildRecipe::Leaf(leaf) => {
                if !roles.is_empty()
                    || !shared.is_empty()
                    || reserve_fragment_slot.is_some() && !leaf.message_purpose.is_message()
                    || first_tuple_child && leaf.message_purpose.is_message()
                {
                    return Err(reject_sources(
                        shared,
                        FragmentHeapCopyRejection::InvalidReference,
                    ));
                }
                let (mut commit, original_roots) = self
                    .install_prepared_leaf_term_build_preserving_roots(
                        lease,
                        existing_roots,
                        binary_vheap_base,
                        leaf,
                        reserve_fragment_slot,
                        ref_events,
                        first_tuple_child,
                        flat_merge,
                    )
                    .map_err(|rejection| RegionSetFragmentInstallFailure {
                        rejection: map_fragment_install_rejection(
                            map_term_build_fragment_rejection(rejection),
                        ),
                        retirement_incident: false,
                    })?;
                let rewritten_existing_roots = commit
                    .rewritten_existing_roots
                    .take()
                    .unwrap_or(original_roots);
                let placed_in_fragment = commit.fragment_span.is_some();
                return Ok(RegionSetImportedTermBuildCommit {
                    cohort_outputs: commit.cohort_outputs,
                    rewritten_existing_roots,
                    exported_root: commit.exported_root,
                    fragment_words: commit.fragment_words,
                    fragment_span: commit.fragment_span,
                    literal_area_admissions: Vec::new(),
                    report: RegionSetFragmentInstallReport {
                        imported_allocation_words: 0,
                        exported_roots: 0,
                        replacement_young_binary_words: commit.replacement_young_binary_words,
                        replacement_old_binary_words: commit.replacement_old_binary_words,
                        imported_young_binary_words: 0,
                        imported_young_binary_leases: 0,
                        placed_in_fragment,
                    },
                    constructed_objects: commit.constructed_objects,
                    constructed_words: commit.constructed_words,
                    allocation_words: commit.allocation_words,
                    retirement_incident: commit.retirement_incident,
                });
            }
        };
        if reserve_fragment_slot.is_some() && !plan.message_purpose.is_message()
            || first_tuple_child && plan.message_purpose.is_message()
        {
            return Err(reject_sources(
                shared,
                FragmentHeapCopyRejection::InvalidReference,
            ));
        }
        let materialization = shared.iter_mut().try_for_each(|source| match source {
            PreparedImportedTermBuildSource::ModuleLiteral(_) => Ok(()),
            PreparedImportedTermBuildSource::OwnedTerm(source) => {
                source.materialize_persistent_map(lease)
            }
        });
        if let Err(rejection) = materialization {
            return Err(reject_sources(
                shared,
                map_store_materialization_rejection(rejection),
            ));
        }
        let constructed_objects = plan
            .node_placements
            .iter()
            .filter(|placement| {
                !matches!(
                    placement,
                    TermBuildNodePlacement::EmptyTuple | TermBuildNodePlacement::LocalPid { .. }
                )
            })
            .count();
        let constructed_words = plan.direct_words;
        let allocation_words = plan.allocation_words;
        let mut shared = Some(shared);
        let selected_root_count = shared
            .as_ref()
            .expect("prepared sources remain live")
            .iter()
            .try_fold(0usize, |total, source| {
                total.checked_add(source.root_count())
            })
            .ok_or_else(|| {
                reject_sources(
                    shared.take().expect("prepared sources remain live"),
                    FragmentHeapCopyRejection::Capacity,
                )
            })?;
        if let Err(rejection) = faults.check(OwnedTermImportBatchFaultPoint::BeforeOutputScratch) {
            return Err(reject_sources(
                shared.take().expect("prepared sources remain live"),
                rejection,
            ));
        }
        let source_count = shared.as_ref().expect("prepared sources remain live").len();
        if let Err(rejection) =
            faults.check(OwnedTermImportBatchFaultPoint::BeforeSourceTransitScratch)
        {
            return Err(reject_sources(
                shared.take().expect("prepared sources remain live"),
                rejection,
            ));
        }
        let mut transits = Vec::<FragmentHeapCopyTransit>::new();
        if transits.try_reserve_exact(source_count).is_err()
            || !has_exact_capacity(&transits, source_count)
        {
            return Err(reject_sources(
                shared.take().expect("prepared sources remain live"),
                FragmentHeapCopyRejection::Allocation,
            ));
        }
        let mut remaining_sources = shared
            .take()
            .expect("prepared sources enter transit once")
            .into_vec()
            .into_iter();
        let mut source_ordinal = 0usize;
        while let Some(source) = remaining_sources.next() {
            source_ordinal = source_ordinal
                .checked_add(1)
                .expect("prepared source count remains bounded");
            if let Err(rejection) = faults.check(
                OwnedTermImportBatchFaultPoint::BeforeSourceAdmission(source_ordinal),
            ) {
                let current_incident = source.retire_contained();
                let previous_incident = transits.drain(..).fold(false, |incident, transit| {
                    transit.retire_contained() || incident
                });
                let remaining_incident = remaining_sources.fold(false, |incident, remaining| {
                    remaining.retire_contained() || incident
                });
                return Err(RegionSetFragmentInstallFailure {
                    rejection: map_fragment_install_rejection(rejection),
                    retirement_incident: current_incident
                        || previous_incident
                        || remaining_incident,
                });
            }
            let (_, binding) = match self.begin_fragment_heap_copy(lease) {
                Ok(pair) => pair,
                Err(rejection) => {
                    let terminal = source.reject_heap_copy_destination(rejection);
                    let previous_incident = transits.drain(..).fold(false, |incident, transit| {
                        transit.retire_contained() || incident
                    });
                    let remaining_incident =
                        remaining_sources.fold(false, |incident, remaining| {
                            let terminal = remaining.reject_heap_copy_destination(rejection);
                            terminal.retirement_panicked || incident
                        });
                    return Err(RegionSetFragmentInstallFailure {
                        rejection: RegionSetFragmentInstallRejection::TermDomain(rejection),
                        retirement_incident: terminal.retirement_panicked
                            || previous_incident
                            || remaining_incident,
                    });
                }
            };
            transits.push(source.into_import_heap_copy_transit(binding));
        }

        let identity = match self.root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(rejection) => {
                let retirement_incident = transits.into_iter().fold(false, |incident, transit| {
                    transit.retire_contained() || incident
                });
                return Err(RegionSetFragmentInstallFailure {
                    rejection: RegionSetFragmentInstallRejection::TermDomain(rejection),
                    retirement_incident,
                });
            }
        };
        for (index, root) in existing_roots.iter().copied().enumerate() {
            if let Err(rejection) = self.shallow_validate_root_word(&identity, root) {
                let retirement_incident = transits.into_iter().fold(false, |incident, transit| {
                    transit.retire_contained() || incident
                });
                return Err(RegionSetFragmentInstallFailure {
                    rejection: RegionSetFragmentInstallRejection::Root { index, rejection },
                    retirement_incident,
                });
            }
        }
        if transits.is_empty() && reserve_fragment_slot.is_none() && ref_events.is_none() {
            match self.try_install_inline_imported_tuple_update(
                lease,
                &existing_roots,
                &roles,
                &plan,
                binary_vheap_base,
                &faults,
            ) {
                Ok(Some(commit)) => {
                    if let Some(refresh) = flat_merge {
                        refresh.refresh(self, lease, &existing_roots);
                    }
                    return Ok(RegionSetImportedTermBuildCommit {
                        cohort_outputs: None,
                        rewritten_existing_roots: existing_roots,
                        exported_root: commit.exported_root,
                        fragment_words: 0,
                        fragment_span: None,
                        literal_area_admissions: Vec::new(),
                        report: RegionSetFragmentInstallReport {
                            imported_allocation_words: 0,
                            exported_roots: 0,
                            replacement_young_binary_words: commit.replacement_young_binary_words,
                            replacement_old_binary_words: commit.replacement_old_binary_words,
                            imported_young_binary_words: 0,
                            imported_young_binary_leases: 0,
                            placed_in_fragment: false,
                        },
                        constructed_objects,
                        constructed_words,
                        allocation_words,
                        retirement_incident: false,
                    });
                }
                Ok(None) => {}
                Err(rejection) => {
                    return Err(RegionSetFragmentInstallFailure {
                        rejection: map_fragment_install_rejection(rejection),
                        retirement_incident: false,
                    });
                }
            }
        }
        self.with_owned(|owner| {
            match owner.install_multi_fragment_copy_with_output_with_fragment_slot_and_ref_events(
                lease,
                existing_roots,
                transits,
                MultiFragmentOutputPlan::ImportedTermBuild { roles, plan },
                binary_vheap_base,
                &faults,
                reserve_fragment_slot,
                None,
                ref_events,
                first_tuple_child,
            ) {
                Ok(success) => {
                    let [exported_root] = success.exported_roots.as_ref() else {
                        unreachable!("one fused imported build publishes one enclosing root")
                    };
                    let fragment_words = if success.fragment_span.is_some() {
                        success
                            .imported_allocation_words
                            .checked_add(allocation_words)
                            .expect("the complete fused build already checked its word bound")
                    } else {
                        0
                    };
                    if let Some(refresh) = flat_merge {
                        refresh.refresh(&success.owner, lease, &success.existing_roots);
                    }
                    let result = Ok(RegionSetImportedTermBuildCommit {
                        cohort_outputs: success.cohort_outputs,
                        rewritten_existing_roots: success.existing_roots,
                        exported_root: *exported_root,
                        fragment_words,
                        fragment_span: success.fragment_span,
                        literal_area_admissions: success.literal_area_admissions,
                        report: RegionSetFragmentInstallReport {
                            imported_allocation_words: success.imported_allocation_words,
                            exported_roots: selected_root_count,
                            replacement_young_binary_words: success.replacement_young_binary_words,
                            replacement_old_binary_words: success.replacement_old_binary_words,
                            imported_young_binary_words: success.imported_binary_vheap.young_words,
                            imported_young_binary_leases: success
                                .imported_binary_vheap
                                .young_leases,
                            placed_in_fragment: fragment_words != 0,
                        },
                        constructed_objects,
                        constructed_words,
                        allocation_words,
                        retirement_incident: success.retirement_incident.is_some(),
                    });
                    (success.owner, result)
                }
                Err(failure) => {
                    let result = Err(RegionSetFragmentInstallFailure {
                        rejection: map_fragment_install_rejection(failure.rejection),
                        retirement_incident: failure.retirement_incident.is_some(),
                    });
                    (failure.owner, result)
                }
            }
        })
    }

    /// Try the existing shallow tuple writer with qualified local record inputs.
    /// A shape or capacity miss retains the same prepared literal cohort.
    ///
    /// # Errors
    /// Returns the original cohort beside an exact lease, source, or build refusal.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the exact prepared cohort"
    )]
    pub fn try_install_prepared_record_build(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        prepared: PreparedModuleLiteralTermBuild,
        base: RegionSetFragmentInstallVHeapBase,
        mut charge: impl FnMut(usize),
    ) -> Result<
        Result<RegionSetTermBuildCommit, PreparedModuleLiteralTermBuild>,
        (
            PreparedModuleLiteralTermBuild,
            RegionSetFragmentInstallRejection,
        ),
    > {
        if !prepared.imported.shared.is_empty() {
            return self.try_install_shared_literal_record_build(
                lease,
                roots,
                prepared,
                base,
                &mut charge,
                OwnedTermImportBatchFaultSelector::default(),
            );
        }
        let attempt = (|| {
            let identity = self
                .root_scan_identity(lease)
                .map_err(FragmentHeapCopyRejection::TermDomain)?;
            for word in roots {
                self.shallow_validate_root_word(&identity, *word)
                    .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?;
            }
            let PreparedTermBuildRecipe::Graph(plan) = &prepared.imported.plan.recipe else {
                return Ok(None);
            };
            self.try_install_inline_imported_tuple_update(
                lease,
                roots,
                &prepared.imported.roles,
                plan,
                base,
                &OwnedTermImportBatchFaultSelector::default(),
            )
        })();
        match attempt {
            Ok(Some(commit)) => Ok(Ok(commit)),
            Ok(None) => Ok(Err(prepared)),
            Err(rejection) => Err((prepared, map_fragment_install_rejection(rejection))),
        }
    }

    // Prepare both the activated graph and enclosing tuple before publishing
    // either. Every miss restores the original move-only literal sources.
    #[allow(
        clippy::type_complexity,
        clippy::result_large_err,
        reason = "refusal returns the original move-only cohort without allocating"
    )]
    pub(super) fn try_install_shared_literal_record_build(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        mut prepared: PreparedModuleLiteralTermBuild,
        base: RegionSetFragmentInstallVHeapBase,
        mut charge: impl FnMut(usize),
        faults: OwnedTermImportBatchFaultSelector,
    ) -> Result<
        Result<RegionSetTermBuildCommit, PreparedModuleLiteralTermBuild>,
        (
            PreparedModuleLiteralTermBuild,
            RegionSetFragmentInstallRejection,
        ),
    > {
        if prepared
            .imported
            .shared
            .iter()
            .any(|source| !matches!(source, PreparedImportedTermBuildSource::ModuleLiteral(_)))
        {
            return Ok(Err(prepared));
        }
        if prepared.may_admit_literal_area_admissions() {
            let vm = lease.vm_identity_domain();
            if prepared.imported.shared.iter().any(|source| {
                let PreparedImportedTermBuildSource::ModuleLiteral(source) = source else {
                    unreachable!("module literal source family was checked")
                };
                !source.belongs_to_vm(&vm)
            }) {
                return Err((
                    prepared,
                    RegionSetFragmentInstallRejection::SourceVmMismatch,
                ));
            }
            let identity = match self.root_scan_identity(lease) {
                Ok(identity) => identity,
                Err(rejection) => {
                    return Err((
                        prepared,
                        map_fragment_install_rejection(FragmentHeapCopyRejection::TermDomain(
                            rejection,
                        )),
                    ));
                }
            };
            if roots
                .iter()
                .any(|root| self.shallow_validate_root_word(&identity, *root).is_err())
            {
                return Err((
                    prepared,
                    map_fragment_install_rejection(FragmentHeapCopyRejection::InvalidReference),
                ));
            }
            return Ok(Err(prepared));
        }
        let mut sources = Vec::new();
        if sources
            .try_reserve_exact(prepared.imported.shared.len())
            .is_err()
        {
            return Err((
                prepared,
                map_fragment_install_rejection(FragmentHeapCopyRejection::Allocation),
            ));
        }
        let mut shared = core::mem::take(&mut prepared.imported.shared).into_vec();
        sources.extend(shared.drain(..).map(|source| {
            let PreparedImportedTermBuildSource::ModuleLiteral(source) = source else {
                unreachable!("module literal source family was checked")
            };
            source.into_nonmoving_copy_source()
        }));
        let copy_faults = faults.copy_selector();
        let attempt = (|| {
            let identity = self
                .root_scan_identity(lease)
                .map_err(FragmentHeapCopyRejection::TermDomain)?;
            for word in roots {
                self.shallow_validate_root_word(&identity, *word)
                    .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?;
            }
            let PreparedTermBuildRecipe::Graph(plan) = &prepared.imported.plan.recipe else {
                return Ok(None);
            };
            charge(
                roots
                    .len()
                    .saturating_add(plan.values.len())
                    .saturating_add(plan.direct_words)
                    .saturating_add(1)
                    .saturating_mul(128),
            );
            let [
                TermBuildNode::TupleUpdate {
                    source: tuple_source,
                    fields,
                },
            ] = plan.nodes.as_slice()
            else {
                return Ok(None);
            };
            let Some(PreparedTermBuildValue::ExistingRoot(source_root)) =
                plan.values.get(*tuple_source)
            else {
                return Ok(None);
            };
            if plan.cold_descriptors != 0
                || plan.young_binary_words != 0
                || plan.active_writable_alias.is_some()
                || plan.direct_words
                    != fields
                        .len()
                        .checked_add(1)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?
                || plan.direct_starts.len() != plan.direct_words
                || plan.direct_starts.first().map(|start| start.shape())
                    != Some(DirectStartShape::Boxed)
                || plan
                    .direct_starts
                    .iter()
                    .skip(1)
                    .any(|start| start.shape() != DirectStartShape::Interior)
                || !matches!(
                    plan.node_placements.as_ref(),
                    [TermBuildNodePlacement::Direct {
                        offset: 0,
                        kind: DirectKind::Boxed
                    }]
                )
                || !matches!(
                    plan.values.get(plan.root),
                    Some(PreparedTermBuildValue::Node(0))
                )
            {
                return Err(FragmentHeapCopyRejection::Destination);
            }
            copy_faults.check(FragmentHeapCopyFaultPoint::BeforePlanning)?;
            let (destination, _) = self
                .begin_fragment_heap_copy(lease)
                .map_err(FragmentHeapCopyRejection::TermDomain)?;
            let source = LiveB5Source::open_region_set_detach(self)
                .map_err(map_fragment_relocation_rejection)?;
            let descriptor = source.descriptor;
            let tuple = *roots
                .get(*source_root)
                .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
            let reference = match tuple
                .decode()
                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
            {
                DecodedExecutionWord::Direct(reference) => reference,
                DecodedExecutionWord::External(_) => return Ok(None),
                _ => return Err(FragmentHeapCopyRejection::InvalidReference),
            };
            let (space, tuple_index, kind) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(*source_root))
                .map_err(map_fragment_relocation_rejection)?;
            let header = source
                .word(space, tuple_index)
                .map_err(map_fragment_relocation_rejection)?;
            if kind != DirectKind::Boxed
                || !matches!(header.decode_control(), Ok(ObjectStorageControl::Header(header))
                if header.kind() == ObjectKind::Tuple && header.payload_words() == fields.len() as u64)
            {
                return Err(FragmentHeapCopyRejection::InvalidReference);
            }
            let mut plans = Vec::new();
            plans
                .try_reserve_exact(sources.len())
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            let mut next_direct = descriptor.young_len;
            let mut next_descriptor = descriptor.cold_len;
            let mut root_count = 0usize;
            let mut constructed_objects = 1usize;
            for (index, fragment) in sources.iter().enumerate() {
                fragment
                    .prepare_literal_area_admissions(Some(&sources[..index]))
                    .map_err(FragmentHeapCopyRejection::from)?;
                faults.check(OwnedTermImportBatchFaultPoint::BeforeSourceAdmission(
                    index + 1,
                ))?;
                let Some(copy_plan) = FragmentCopyPlan::prepare_qualified_direct_charging(
                    fragment,
                    next_direct,
                    next_descriptor,
                    &copy_faults,
                    &source,
                    &lease.vm_identity_domain(),
                    Some((&sources[..index], &plans)),
                    None,
                    &mut charge,
                )?
                else {
                    return Ok(None);
                };
                if copy_plan
                    .descriptor_inputs
                    .iter()
                    .any(|input| !match input {
                        Some(PreparedFragmentDescriptor::Fun(fun)) => {
                            fun.carrier == FunCarrier::GlobalExport
                                && fun.source_children.is_empty()
                                && fun.destination_children.is_empty()
                        }
                        _ => false,
                    })
                    || copy_plan.binary_inputs.iter().any(Option::is_some)
                    || copy_plan.direct_starts.len() != copy_plan.direct_words
                    || copy_plan.objects().iter().any(|object| {
                        object.reused.is_none()
                            && (object.binary_lease_slot.is_some()
                                || !matches!(
                                    (object.root.shape(), object.placement),
                                    (
                                        FragmentObjectShape::Pid,
                                        FragmentCopyPlacement::LocalPid { .. }
                                    ) | (
                                        FragmentObjectShape::Float | FragmentObjectShape::Ref,
                                        FragmentCopyPlacement::Direct {
                                            kind: DirectKind::Boxed,
                                            ..
                                        }
                                    ) | (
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
                                        FragmentCopyPlacement::Direct {
                                            kind: DirectKind::Boxed,
                                            ..
                                        }
                                    ) | (
                                        FragmentObjectShape::HamtMap,
                                        FragmentCopyPlacement::Direct {
                                            kind: DirectKind::Boxed,
                                            ..
                                        }
                                    ) | (
                                        FragmentObjectShape::Fun,
                                        FragmentCopyPlacement::Cold { .. }
                                    )
                                ))
                    })
                {
                    return Ok(None);
                }
                next_direct = next_direct
                    .checked_add(copy_plan.direct_words)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                next_descriptor = next_descriptor
                    .checked_add(copy_plan.descriptor_inputs.len())
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                root_count = root_count
                    .checked_add(copy_plan.exported().len())
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                constructed_objects = constructed_objects
                    .checked_add(
                        copy_plan
                            .objects()
                            .iter()
                            .filter(|object| object.reused.is_none())
                            .count(),
                    )
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                plans.push(copy_plan);
                faults.check(OwnedTermImportBatchFaultPoint::AfterSourcePlan(index + 1))?;
            }
            let tuple_start = next_direct;
            let young_end = tuple_start
                .checked_add(plan.direct_words)
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            if young_end > descriptor.young_capacity
                || !collection::direct_tail_fits(descriptor, young_end)
            {
                return Ok(None);
            }
            let record_count = next_descriptor - descriptor.cold_len;
            let Some(record_plans) =
                Self::prepare_fragment_tail_record_layout(&source, &mut plans, record_count)?
            else {
                return Ok(None);
            };
            Self::assign_fragment_tail_record_layout(&source, &mut plans, &record_plans)?;
            let cold_end = Self::prepared_fragment_cold_len(&source, &record_plans)?;
            charge(
                record_plans
                    .iter()
                    .fold(0usize, |bytes, plan| {
                        bytes.saturating_add(plan.kind.layout().size())
                    })
                    .saturating_mul(128),
            );
            for index in descriptor.young_len..young_end {
                if source
                    .start(DirectSpace::Young, index)
                    .map_err(map_fragment_relocation_rejection)?
                    != DirectStartShape::Vacant
                    || !matches!(
                        source
                            .word(DirectSpace::Young, index)
                            .map_err(map_fragment_relocation_rejection)?
                            .decode_control(),
                        Ok(ObjectStorageControl::Uninitialized)
                    )
                {
                    return Err(FragmentHeapCopyRejection::Destination);
                }
            }
            copy_faults.check(FragmentHeapCopyFaultPoint::AfterPlanning)?;
            faults.check(OwnedTermImportBatchFaultPoint::AfterCumulativeLayout)?;
            let (mut tail, literal_starts, private_map_starts, exported) =
                Self::prepare_direct_fragment_tail(
                    &source,
                    &sources,
                    &plans,
                    &record_plans,
                    next_direct,
                    root_count,
                    &copy_faults,
                )?;
            tail.words
                .try_reserve_exact(plan.direct_words)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            let added_words = young_end
                .checked_sub(descriptor.young_len)
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            let mut starts = Vec::new();
            starts
                .try_reserve_exact(added_words)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            starts.extend_from_slice(&literal_starts);
            starts.extend(plan.direct_starts.iter().map(|start| start.shape()));
            let starts = finish_exact_box(starts, added_words)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            let identity = self
                .root_scan_identity(lease)
                .map_err(FragmentHeapCopyRejection::TermDomain)?;
            let mut admission = self.root_admission_view();
            tail.words.push(header);
            for (offset, update) in fields.iter().copied().enumerate() {
                let mut planned_shared = false;
                let word = match update {
                    None => source
                        .word(
                            space,
                            tuple_index
                                .checked_add(offset)
                                .and_then(|n| n.checked_add(1))
                                .ok_or(FragmentHeapCopyRejection::Capacity)?,
                        )
                        .map_err(map_fragment_relocation_rejection)?
                        .decode_execution()
                        .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?,
                    Some(value) => match plan
                        .values
                        .get(value)
                        .ok_or(FragmentHeapCopyRejection::InvalidReference)?
                    {
                        PreparedTermBuildValue::ExistingRoot(root) => *roots
                            .get(*root)
                            .ok_or(FragmentHeapCopyRejection::InvalidRoot)?,
                        PreparedTermBuildValue::Inline(word) => *word,
                        PreparedTermBuildValue::ImportedRole(role) => match prepared
                            .imported
                            .roles
                            .get(*role)
                            .ok_or(FragmentHeapCopyRejection::InvalidRoot)?
                        {
                            PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::Small(
                                value,
                            )) => ExecutionWord::small(*value)
                                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?,
                            PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::Atom(
                                atom,
                            )) => ExecutionWord::atom(atom.index())
                                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?,
                            PreparedImportedTermBuildRole::Inline(
                                DetachedInlineTerm::EmptyTuple,
                            ) => ExecutionWord::empty_tuple(),
                            PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::Nil) => {
                                ExecutionWord::nil()
                            }
                            PreparedImportedTermBuildRole::SharedRoot {
                                source: source_index,
                                root,
                            } => {
                                let copy_plan = plans
                                    .get(*source_index)
                                    .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                                if *root >= copy_plan.exported().len() {
                                    return Err(FragmentHeapCopyRejection::InvalidRoot);
                                }
                                let preceding = plans[..*source_index].iter().try_fold(
                                    0usize,
                                    |count, plan| {
                                        count
                                            .checked_add(plan.exported().len())
                                            .ok_or(FragmentHeapCopyRejection::Capacity)
                                    },
                                )?;
                                planned_shared = true;
                                *exported
                                    .get(
                                        preceding
                                            .checked_add(*root)
                                            .ok_or(FragmentHeapCopyRejection::Capacity)?,
                                    )
                                    .ok_or(FragmentHeapCopyRejection::InvalidRoot)?
                            }
                        },
                        PreparedTermBuildValue::Node(_) => {
                            return Err(FragmentHeapCopyRejection::InvalidReference);
                        }
                    },
                };
                // Shared words name exact qualified copy-plan exports, which
                // remain vacant until this sole commit. Live edges use admission.
                if !planned_shared {
                    admission
                        .admit(&identity, word)
                        .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?;
                }
                tail.words.push(ObjectStorageWord::execution(word));
                copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedWord(
                    tail.words.len(),
                ))?;
            }
            let pointer = destination_direct_pointer(source.core, DirectSpace::Young, tuple_start)
                .map_err(|rejection| map_fragment_relocation_rejection(rejection.into()))?;
            let exported_root = ExecutionWord::direct(pointer, DirectKind::Boxed)
                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?;
            tail.records = Self::prepare_fragment_tail_records(
                &source,
                &mut plans,
                &record_plans,
                tail.placement,
                &copy_faults,
            )?;
            tail.prepare_literal_area_slots(&source)?;
            tail.cold_end = cold_end;
            let first_byte = descriptor.young_len / STARTS_PER_BYTE;
            let end_byte = packed_start_bytes(young_end).map_err(map_fragment_build_rejection)?;
            for byte in first_byte..end_byte {
                copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedStartByte(
                    byte - first_byte + 1,
                ))?;
            }
            copy_faults.check(FragmentHeapCopyFaultPoint::AfterCandidateValidation)?;
            copy_faults.check(FragmentHeapCopyFaultPoint::BeforeFinalMatch)?;
            source
                .marker()
                .validate_fragment_heap_copy_destination(&destination, lease)
                .map_err(|rejection| {
                    FragmentHeapCopyRejection::Admission(
                        FragmentHeapCopyAdmissionRejection::Binding(rejection),
                    )
                })?;
            copy_faults.check(FragmentHeapCopyFaultPoint::BeforeSwap)?;
            tail.young_end = young_end;
            Ok(Some((
                tail,
                starts,
                private_map_starts,
                exported_root,
                constructed_objects,
                added_words,
            )))
        })();
        match attempt {
            Ok(Some((
                tail,
                starts,
                private_map_starts,
                exported_root,
                constructed_objects,
                constructed_words,
            ))) => {
                if let Err((rejection, retirement_incident)) =
                    self.try_commit_prepared_term_tail(PreparedTermBuildTail {
                        placement: HeapObjectPlacement::Heap,
                        starts: PreparedTermTailStarts::Fragment {
                            shapes: &starts,
                            private_map_starts: &private_map_starts,
                        },
                        ..tail
                    })
                {
                    shared.extend(sources.into_iter().map(|source| {
                        PreparedImportedTermBuildSource::ModuleLiteral(
                            PreparedSharedModuleLiteralImport::from_nonmoving_copy_source(source),
                        )
                    }));
                    prepared.imported.shared = shared.into_boxed_slice();
                    let rejection = if retirement_incident {
                        RegionSetFragmentInstallRejection::PreparationPanicked
                    } else {
                        map_fragment_install_rejection(map_fragment_relocation_rejection(rejection))
                    };
                    return Err((prepared, rejection));
                }
                let mut retirement_incident = false;
                for source in sources {
                    retirement_incident |= source.retire_contained();
                }
                Ok(Ok(RegionSetTermBuildCommit {
                    cohort_outputs: None,
                    rewritten_existing_roots: None,
                    exported_root,
                    constructed_objects,
                    constructed_words,
                    allocation_words: constructed_words,
                    fragment_words: 0,
                    fragment_span: None,
                    replacement_young_binary_words: base.young_binary_words,
                    replacement_old_binary_words: base.old_binary_words,
                    retirement_incident,
                }))
            }
            other => {
                shared.extend(sources.into_iter().map(|source| {
                    PreparedImportedTermBuildSource::ModuleLiteral(
                        PreparedSharedModuleLiteralImport::from_nonmoving_copy_source(source),
                    )
                }));
                prepared.imported.shared = shared.into_boxed_slice();
                match other {
                    Ok(None) => Ok(Err(prepared)),
                    Err(rejection) => Err((prepared, map_fragment_install_rejection(rejection))),
                    Ok(Some(_)) => unreachable!("successful fitting commit handled above"),
                }
            }
        }
    }

    pub(super) fn prepare_fragment_tail_record_layout(
        source: &LiveB5Source<'_>,
        plans: &mut [FragmentCopyPlan],
        record_count: usize,
    ) -> Result<Option<BuildVec<DescriptorRecordPlan>>, FragmentHeapCopyRejection> {
        let requested_record_count = record_count;
        FragmentCopyPlan::coalesce_literal_area_descriptors(plans, source.descriptor.cold_len)?;
        let record_count = plans
            .iter()
            .try_fold(0_usize, |count, plan| {
                count.checked_add(plan.descriptor_inputs.len())
            })
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        if record_count > requested_record_count {
            return Err(FragmentHeapCopyRejection::Capacity);
        }
        let cold_slots =
            match prepare_cold_slot_append(source, record_count).map_err(|error| match error {
                B5BuildRejection::AllocationFailure => FragmentHeapCopyRejection::Allocation,
                _ => FragmentHeapCopyRejection::Destination,
            })? {
                Some(slots) => slots,
                None => return Ok(None),
            };
        Self::prepare_fragment_tail_record_layout_at_slots(plans, &cold_slots.indices).map(Some)
    }

    pub(super) fn prepare_fragment_tail_record_layout_at_slots(
        plans: &[FragmentCopyPlan],
        slots: &[usize],
    ) -> Result<BuildVec<DescriptorRecordPlan>, FragmentHeapCopyRejection> {
        let mut record_plans = BuildVec::new_in(capture_allocator());
        record_plans
            .try_reserve_exact(slots.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        for input in plans.iter().flat_map(|plan| plan.descriptor_inputs.iter()) {
            let kind = match input {
                Some(PreparedFragmentDescriptor::Fun(_)) => DescriptorRecordKind::ResidentFun,
                Some(PreparedFragmentDescriptor::Resident(ResidentDescriptorInput::Pid(_))) => {
                    DescriptorRecordKind::ResidentPid
                }
                Some(PreparedFragmentDescriptor::Resident(ResidentDescriptorInput::Ref(_))) => {
                    DescriptorRecordKind::ResidentRef
                }
                Some(PreparedFragmentDescriptor::Resident(ResidentDescriptorInput::BigInt(_))) => {
                    DescriptorRecordKind::ResidentBigInt
                }
                Some(PreparedFragmentDescriptor::Resident(
                    ResidentDescriptorInput::LiteralArea(_),
                )) => DescriptorRecordKind::ResidentLiteralArea,
                Some(PreparedFragmentDescriptor::Resident(
                    ResidentDescriptorInput::BinaryLease(_),
                )) => DescriptorRecordKind::ResidentBinaryLease,
                _ => return Err(FragmentHeapCopyRejection::InvalidReference),
            };
            let offset = *slots
                .get(record_plans.len())
                .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
            record_plans.push(DescriptorRecordPlan {
                kind,
                index: offset,
            });
        }
        if record_plans.len() != slots.len() {
            return Err(FragmentHeapCopyRejection::InvalidReference);
        }
        Ok(record_plans)
    }

    pub(super) fn assign_fragment_tail_record_layout(
        source: &LiveB5Source<'_>,
        plans: &mut [FragmentCopyPlan],
        record_plans: &[DescriptorRecordPlan],
    ) -> Result<(), FragmentHeapCopyRejection> {
        for plan in plans {
            plan.assign_cold_slots(source.descriptor.cold_len, record_plans)?;
        }
        Ok(())
    }

    pub(super) fn prepared_fragment_cold_len(
        source: &LiveB5Source<'_>,
        record_plans: &[DescriptorRecordPlan],
    ) -> Result<usize, FragmentHeapCopyRejection> {
        record_plans
            .iter()
            .try_fold(source.descriptor.cold_len, |len, plan| {
                plan.index
                    .checked_add(1)
                    .map(|end| len.max(end))
                    .ok_or(FragmentHeapCopyRejection::Capacity)
            })
    }

    #[allow(
        clippy::type_complexity,
        reason = "the existing tail writer consumes checked record triples"
    )]
    pub(super) fn prepare_fragment_tail_records(
        source: &LiveB5Source<'_>,
        plans: &mut [FragmentCopyPlan],
        record_plans: &[DescriptorRecordPlan],
        placement: HeapObjectPlacement,
        copy_faults: &FragmentHeapCopyFaultSelector,
    ) -> Result<
        BuildVec<(
            DescriptorRecordPlan,
            Option<PreparedTermBuildTailRecord>,
            ColdDescriptorSlot,
        )>,
        FragmentHeapCopyRejection,
    > {
        let record_count = record_plans.len();
        let mut records = BuildVec::new_in(capture_allocator());
        records
            .try_reserve_exact(record_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut ordinal = 0usize;
        for copy_plan in plans {
            let inputs = copy_plan.take_descriptor_inputs();
            for input in inputs {
                let record = match input {
                    Some(PreparedFragmentDescriptor::Resident(
                        record @ (ResidentDescriptorInput::Pid(_)
                        | ResidentDescriptorInput::Ref(_)
                        | ResidentDescriptorInput::BigInt(_)
                        | ResidentDescriptorInput::LiteralArea(_)
                        | ResidentDescriptorInput::BinaryLease(_)),
                    )) => record,
                    Some(PreparedFragmentDescriptor::Fun(fun)) => {
                        copy_faults.check_allocation(
                            FragmentHeapCopyFaultPoint::BeforeFunDestinationChildrenBox,
                        )?;
                        let descriptor = ResidentFunDescriptor {
                            module: fun.module,
                            function: fun.function,
                            creator: fun.creator,
                            children: ResidentChildren::new(Box::new([])),
                            new_uniq: fun.new_uniq,
                            arity: fun.arity,
                            fun_label: fun.fun_label,
                            index: fun.index,
                            old_index: fun.old_index,
                            old_uniq: fun.old_uniq,
                            carrier: fun.carrier,
                        };
                        descriptor.validate_marker(source.marker()).map_err(|_| {
                            FragmentHeapCopyRejection::Projection(
                                FragmentProjectionRejection::MalformedObject,
                            )
                        })?;
                        ResidentDescriptorInput::Fun(descriptor)
                    }
                    _ => return Err(FragmentHeapCopyRejection::InvalidReference),
                };
                let record_plan = record_plans[ordinal];
                records.push((
                    record_plan,
                    Some(PreparedTermBuildTailRecord::Resident(
                        ColdRecord::prepare(record, source.core.cold.allocator())
                            .map_err(map_fragment_build_rejection)?,
                    )),
                    ColdDescriptorSlot {
                        generation: source
                            .core
                            .cold
                            .get(record_plan.index)
                            .map_or(DescriptorSlotGeneration::INITIAL, |slot| slot.generation),
                        age: HeapObjectAge::Fresh,
                        placement,
                    },
                ));
                ordinal += 1;
                copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedRecord(ordinal))?;
                copy_faults.check(FragmentHeapCopyFaultPoint::PanicAfterImportedRecord(
                    ordinal,
                ))?;
                copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedSlot(ordinal))?;
            }
        }
        Ok(records)
    }

    pub(super) fn precompute_fragment_tail_binary_vheap(
        records: &[(
            DescriptorRecordPlan,
            Option<PreparedTermBuildTailRecord>,
            ColdDescriptorSlot,
        )],
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<(B5BinaryVHeapScan, usize), FragmentHeapCopyRejection> {
        let mut imported_binary_vheap = B5BinaryVHeapScan::default();
        let mut young_policy_credit = 0usize;
        let mut young_policy_charge = 0usize;
        for (plan, record, _) in records {
            if plan.kind != DescriptorRecordKind::ResidentBinaryLease {
                continue;
            }
            let Some(PreparedTermBuildTailRecord::Resident(record)) = record.as_ref() else {
                return Err(FragmentHeapCopyRejection::Destination);
            };
            let lease = record.binary_lease();
            lease
                .validate_process_ownership()
                .map_err(|_| FragmentHeapCopyRejection::Destination)?;
            if lease.borrowed_immutable() {
                continue;
            }
            if lease.generation() != BinaryLeaseGeneration::Young {
                return Err(FragmentHeapCopyRejection::Destination);
            }
            young_policy_credit = young_policy_credit
                .checked_add(lease.policy_credited_words())
                .ok_or(FragmentHeapCopyRejection::YoungBinaryVHeapAccountingOverflow)?;
            young_policy_charge = young_policy_charge
                .checked_add(lease.policy_charge_words())
                .ok_or(FragmentHeapCopyRejection::YoungBinaryVHeapAccountingOverflow)?;
            fold_binary_lease_charge(
                BinaryLeaseGeneration::Young,
                lease.retained_words(),
                1,
                &mut imported_binary_vheap,
            )
            .map_err(|_| FragmentHeapCopyRejection::YoungBinaryVHeapAccountingOverflow)?;
        }
        let replacement_young_binary_words = binary_vheap_base
            .young_binary_words
            .checked_add(imported_binary_vheap.young_words)
            .ok_or(FragmentHeapCopyRejection::YoungBinaryVHeapAccountingOverflow)?;
        Ok((imported_binary_vheap, replacement_young_binary_words))
    }

    fn try_install_inline_imported_tuple_update(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        roles: &[PreparedImportedTermBuildRole],
        plan: &PreparedGraphTermBuild,
        binary_base: RegionSetFragmentInstallVHeapBase,
        import_faults: &OwnedTermImportBatchFaultSelector,
    ) -> Result<Option<RegionSetTermBuildCommit>, FragmentHeapCopyRejection> {
        if plan.cohort_outputs.is_some() {
            return Ok(None);
        }
        let [
            TermBuildNode::TupleUpdate {
                source: tuple_source,
                fields,
            },
        ] = plan.nodes.as_slice()
        else {
            return Ok(None);
        };
        if roles
            .iter()
            .any(|role| !matches!(role, PreparedImportedTermBuildRole::Inline(_)))
        {
            return Ok(None);
        }
        let Some(PreparedTermBuildValue::ExistingRoot(source_root)) =
            plan.values.get(*tuple_source)
        else {
            return Ok(None);
        };
        let copy_faults = import_faults.copy_selector();
        copy_faults.check(FragmentHeapCopyFaultPoint::BeforePlanning)?;
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(map_fragment_relocation_rejection)?;
        let descriptor = source.descriptor;
        let young_end = descriptor
            .young_len
            .checked_add(plan.direct_words)
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        if young_end > descriptor.young_capacity
            || !collection::direct_tail_fits(descriptor, young_end)
        {
            return Ok(None);
        }
        if plan.cold_descriptors != 0
            || plan.young_binary_words != 0
            || plan.direct_words
                != fields
                    .len()
                    .checked_add(1)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?
            || plan.direct_starts.len() != plan.direct_words
            || plan.direct_starts.first().map(|start| start.shape())
                != Some(DirectStartShape::Boxed)
            || plan
                .direct_starts
                .iter()
                .skip(1)
                .any(|start| start.shape() != DirectStartShape::Interior)
            || plan.active_writable_alias.is_some()
            || !matches!(
                plan.node_placements.as_ref(),
                [TermBuildNodePlacement::Direct {
                    offset: 0,
                    kind: DirectKind::Boxed
                }]
            )
            || !matches!(
                plan.values.get(plan.root),
                Some(PreparedTermBuildValue::Node(0))
            )
        {
            return Err(FragmentHeapCopyRejection::Destination);
        }
        let tuple = *roots
            .get(*source_root)
            .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
        let reference = match tuple
            .decode()
            .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
        {
            DecodedExecutionWord::Direct(reference) => reference,
            DecodedExecutionWord::External(_) => return Ok(None),
            _ => return Err(FragmentHeapCopyRejection::InvalidReference),
        };
        let (space, index, kind) = source
            .direct_coordinate(reference, RelocationWordLocation::Root(*source_root))
            .map_err(map_fragment_relocation_rejection)?;
        let header = source
            .word(space, index)
            .map_err(map_fragment_relocation_rejection)?;
        if kind != DirectKind::Boxed
            || !matches!(header.decode_control(), Ok(ObjectStorageControl::Header(header))
            if header.kind() == ObjectKind::Tuple && header.payload_words() == fields.len() as u64)
        {
            return Err(FragmentHeapCopyRejection::InvalidReference);
        }
        for index in descriptor.young_len..young_end {
            if source
                .start(DirectSpace::Young, index)
                .map_err(map_fragment_relocation_rejection)?
                != DirectStartShape::Vacant
                || !matches!(
                    source
                        .word(DirectSpace::Young, index)
                        .map_err(map_fragment_relocation_rejection)?
                        .decode_control(),
                    Ok(ObjectStorageControl::Uninitialized)
                )
            {
                return Err(FragmentHeapCopyRejection::Destination);
            }
        }
        copy_faults.check(FragmentHeapCopyFaultPoint::AfterPlanning)?;
        import_faults.check(OwnedTermImportBatchFaultPoint::AfterCumulativeLayout)?;
        let mut inline_roles = Vec::new();
        inline_roles
            .try_reserve_exact(roles.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        for role in roles {
            let PreparedImportedTermBuildRole::Inline(role) = role else {
                unreachable!("inline roles were checked")
            };
            inline_roles.push(
                match role {
                    DetachedInlineTerm::Small(value) => ExecutionWord::small(*value),
                    DetachedInlineTerm::Atom(atom) => ExecutionWord::atom(atom.index()),
                    DetachedInlineTerm::EmptyTuple => Ok(ExecutionWord::empty_tuple()),
                    DetachedInlineTerm::Nil => Ok(ExecutionWord::nil()),
                }
                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?,
            );
        }
        let mut words = BuildVec::new_in(capture_allocator());
        words
            .try_reserve_exact(plan.direct_words)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let identity = self
            .root_scan_identity(lease)
            .map_err(FragmentHeapCopyRejection::TermDomain)?;
        let mut admission = self.root_admission_view();
        words.push(header);
        let mut work = B5RelocationWork::default();
        for (offset, update) in fields.iter().copied().enumerate() {
            let word = if let Some(value) = update {
                if matches!(
                    plan.values.get(value),
                    Some(PreparedTermBuildValue::Node(_))
                ) {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
                resolve_term_build_value(
                    plan,
                    roots,
                    &inline_roles,
                    value,
                    &source,
                    source.core,
                    descriptor.young_len,
                    descriptor.cold_len,
                    RelocationWordLocation::Direct {
                        space: DirectSpace::Young,
                        index: descriptor.young_len + offset + 1,
                    },
                    &mut work,
                )
                .map_err(map_term_build_fragment_rejection)?
            } else {
                source
                    .word(
                        space,
                        index
                            .checked_add(offset)
                            .and_then(|index| index.checked_add(1))
                            .ok_or(FragmentHeapCopyRejection::Capacity)?,
                    )
                    .map_err(map_fragment_relocation_rejection)?
                    .decode_execution()
                    .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
            };
            words.push(ObjectStorageWord::execution(word));
            admission
                .admit(&identity, word)
                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?;
        }
        // Published resident graphs already retain validated descendants.
        // This nonmoving append introduces only a tuple header and admitted
        // child edges. Their exact owner loci suffice; no descendant moves,
        // lease is added or retired, or collection proof is claimed.
        let exported_root = resolve_term_build_value(
            plan,
            roots,
            &inline_roles,
            plan.root,
            &source,
            source.core,
            descriptor.young_len,
            descriptor.cold_len,
            RelocationWordLocation::Root(0),
            &mut work,
        )
        .map_err(map_term_build_fragment_rejection)?;
        let (destination, _) = self
            .begin_fragment_heap_copy(lease)
            .map_err(FragmentHeapCopyRejection::TermDomain)?;
        copy_faults.check(FragmentHeapCopyFaultPoint::AfterCandidateValidation)?;
        copy_faults.check(FragmentHeapCopyFaultPoint::BeforeFinalMatch)?;
        source
            .marker()
            .validate_fragment_heap_copy_destination(&destination, lease)
            .map_err(|rejection| {
                FragmentHeapCopyRejection::Admission(FragmentHeapCopyAdmissionRejection::Binding(
                    rejection,
                ))
            })?;
        copy_faults.check(FragmentHeapCopyFaultPoint::BeforeSwap)?;
        let tail = PreparedTermBuildTail {
            placement: HeapObjectPlacement::Heap,
            publication: source.marker().pin_receipt(),
            descriptor,
            young_end,
            cold_end: descriptor.cold_len,
            words,
            starts: PreparedTermTailStarts::Planned(&plan.direct_starts),
            records: BuildVec::new_in(capture_allocator()),
            literal_area_slot_reservation: None,
        };
        self.commit_prepared_term_tail(tail);
        Ok(Some(RegionSetTermBuildCommit {
            cohort_outputs: None,
            rewritten_existing_roots: None,
            exported_root,
            constructed_objects: 1,
            constructed_words: plan.direct_words,
            allocation_words: plan.allocation_words,
            fragment_words: 0,
            fragment_span: None,
            replacement_young_binary_words: binary_base.young_binary_words,
            replacement_old_binary_words: binary_base.old_binary_words,
            retirement_incident: false,
        }))
    }

    /// Install one prepared ordered owned-term cohort into this same-VM owner.
    ///
    /// Inline words and the complete output scratch are prepared before the
    /// optional shared Fragment enters heap-copy transit. Compound roles must
    /// all originate from one backing and therefore publish through one copy
    /// plan, preserving aliases between exception or result fields.
    #[doc(hidden)]
    pub fn install_prepared_same_vm_owned_term_cohort(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        prepared: PreparedOwnedTermCohort,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<RegionSetOwnedTermCohortInstallCommit, RegionSetFragmentInstallFailure> {
        self.install_prepared_same_vm_owned_term_import_batch(
            lease,
            existing_roots,
            prepared.batch,
            binary_vheap_base,
        )
    }

    /// Import one ordered, independently backed owned-value batch atomically.
    ///
    /// Portable roles are already destination-resolved. Every compound role
    /// sharing a backing enters one Fragment copy plan; all plans join the same
    /// stopped replacement candidate and publish together. No source can
    /// become resident through a partial commit.
    #[doc(hidden)]
    pub fn install_prepared_same_vm_owned_term_import_batch(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        prepared: PreparedOwnedTermImportBatch,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<RegionSetOwnedTermCohortInstallCommit, RegionSetFragmentInstallFailure> {
        self.install_prepared_same_vm_owned_term_import_batch_inner(
            lease,
            existing_roots,
            prepared,
            binary_vheap_base,
            OwnedTermImportBatchFaultSelector::default(),
            None,
            None,
            None,
            None,
        )
    }

    /// Reserve the destination's fragment seat before the same atomic import.
    ///
    /// # Errors
    /// Returns the original import failure or callback refusal before commit.
    #[doc(hidden)]
    pub fn install_prepared_same_vm_owned_term_import_batch_with_fragment_slot(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        prepared: PreparedOwnedTermImportBatch,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        mut reserve_fragment_slot: impl FnMut() -> Result<(), RegionSetTermBuildRejection>,
    ) -> Result<RegionSetOwnedTermCohortInstallCommit, RegionSetFragmentInstallFailure> {
        self.install_prepared_same_vm_owned_term_import_batch_inner(
            lease,
            existing_roots,
            prepared,
            binary_vheap_base,
            OwnedTermImportBatchFaultSelector::default(),
            Some(&mut reserve_fragment_slot),
            None,
            None,
            None,
        )
    }

    /// Import an ordered owned-term cohort and report local reference values
    /// visited by the same semantic Fragment discovery traversal.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "the original commit retains independent root, reservation, event and merge loans"
    )]
    pub fn install_prepared_same_vm_owned_term_import_batch_with_fragment_slot_and_ref_events(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        prepared: PreparedOwnedTermImportBatch,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        mut reserve_fragment_slot: impl FnMut() -> Result<(), RegionSetTermBuildRejection>,
        ref_event: Option<&mut dyn FnMut([u32; 3])>,
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
    ) -> Result<RegionSetOwnedTermCohortInstallCommit, RegionSetFragmentInstallFailure> {
        self.install_prepared_same_vm_owned_term_import_batch_inner(
            lease,
            existing_roots,
            prepared,
            binary_vheap_base,
            OwnedTermImportBatchFaultSelector::default(),
            Some(&mut reserve_fragment_slot),
            None,
            ref_event,
            flat_merge,
        )
    }

    /// Prepare a replacement carrier receipt before a CLA Fragment copy swaps
    /// the resident owner. The callback may allocate a flat append receipt;
    /// its refusal leaves both the owner and original Inbox carrier intact.
    #[doc(hidden)]
    pub fn install_prepared_same_vm_owned_term_import_batch_with_fragment_span_preparation(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        prepared: PreparedOwnedTermImportBatch,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        mut prepare_span: impl FnMut(
            &RegionSetLiteralAreaFragmentSpan,
            usize,
        ) -> Result<(), RegionSetTermBuildRejection>,
    ) -> Result<RegionSetOwnedTermCohortInstallCommit, RegionSetFragmentInstallFailure> {
        self.install_prepared_same_vm_owned_term_import_batch_inner(
            lease,
            existing_roots,
            prepared,
            binary_vheap_base,
            OwnedTermImportBatchFaultSelector::default(),
            None,
            Some(&mut prepare_span),
            None,
            None,
        )
    }

    #[cfg(test)]
    pub(super) fn install_prepared_same_vm_owned_term_import_batch_with_fault(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        prepared: PreparedOwnedTermImportBatch,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        fault: OwnedTermImportBatchFaultPoint,
    ) -> Result<RegionSetOwnedTermCohortInstallCommit, RegionSetFragmentInstallFailure> {
        self.install_prepared_same_vm_owned_term_import_batch_inner(
            lease,
            existing_roots,
            prepared,
            binary_vheap_base,
            OwnedTermImportBatchFaultSelector::selected(fault),
            None,
            None,
            None,
            None,
        )
    }

    #[allow(
        clippy::unnecessary_fold,
        reason = "every prepared source must retire before transaction rejection returns"
    )]
    #[allow(
        clippy::too_many_arguments,
        reason = "one owned import commit carries roots and independent reservation and observation hooks"
    )]
    fn install_prepared_same_vm_owned_term_import_batch_inner(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        prepared: PreparedOwnedTermImportBatch,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        faults: OwnedTermImportBatchFaultSelector,
        reserve_fragment_slot: Option<&mut dyn FnMut() -> Result<(), RegionSetTermBuildRejection>>,
        prepare_fragment_span: Option<&mut RegionSetFragmentSpanPreparer<'_>>,
        ref_events: Option<&mut dyn FnMut([u32; 3])>,
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
    ) -> Result<RegionSetOwnedTermCohortInstallCommit, RegionSetFragmentInstallFailure> {
        fn reject_pretransit_sources(
            shared: Box<[PreparedSharedOwnedTermImport]>,
            rejection: FragmentHeapCopyRejection,
        ) -> RegionSetFragmentInstallFailure {
            let retirement_incident = shared
                .into_vec()
                .into_iter()
                .fold(false, |incident, source| {
                    source.retire_contained() || incident
                });
            RegionSetFragmentInstallFailure {
                rejection: map_fragment_install_rejection(rejection),
                retirement_incident,
            }
        }

        if let Some(refresh) = &flat_merge {
            let valid = self
                .root_scan_identity(lease)
                .ok()
                .is_some_and(|identity| refresh.validate(self, &identity, &existing_roots).is_ok());
            if !valid {
                let (_, shared) = prepared.into_import_parts();
                return Err(reject_pretransit_sources(
                    shared,
                    FragmentHeapCopyRejection::Destination,
                ));
            }
        }
        let prepared = match prepared.materialize_store_sources(lease) {
            Ok(prepared) => prepared,
            Err((prepared, rejection)) => {
                let (_, shared) = prepared.into_import_parts();
                return Err(reject_pretransit_sources(
                    shared,
                    map_store_materialization_rejection(rejection),
                ));
            }
        };
        let incoming_message_copy = prepared.incoming_message_copy;
        let (roles, shared) = prepared.into_import_parts();
        let mut shared = Some(shared);
        if let Err(rejection) = faults.check(OwnedTermImportBatchFaultPoint::BeforeOutputScratch) {
            return Err(reject_pretransit_sources(
                shared.take().expect("prepared sources remain live"),
                rejection,
            ));
        }
        let mut outputs = Vec::new();
        if outputs.try_reserve_exact(roles.len()).is_err() {
            return Err(reject_pretransit_sources(
                shared.take().expect("prepared sources remain live"),
                FragmentHeapCopyRejection::Allocation,
            ));
        }
        if !has_exact_capacity(&outputs, roles.len()) {
            return Err(reject_pretransit_sources(
                shared.take().expect("prepared sources remain live"),
                FragmentHeapCopyRejection::Allocation,
            ));
        }
        for role in &roles {
            let word = match match role {
                PreparedOwnedTermImportRole::Inline(DetachedInlineTerm::Small(value)) => {
                    self.small_word(*value)
                }
                PreparedOwnedTermImportRole::Inline(DetachedInlineTerm::Atom(atom)) => {
                    self.atom_word(atom)
                }
                PreparedOwnedTermImportRole::Inline(DetachedInlineTerm::EmptyTuple) => {
                    Ok(ExecutionWord::empty_tuple())
                }
                PreparedOwnedTermImportRole::Inline(DetachedInlineTerm::Nil) => Ok(self.nil_word()),
                PreparedOwnedTermImportRole::SharedRoot { .. } => Ok(self.nil_word()),
            } {
                Ok(word) => word,
                Err(_) => {
                    return Err(reject_pretransit_sources(
                        shared.take().expect("prepared sources remain live"),
                        FragmentHeapCopyRejection::Destination,
                    ));
                }
            };
            outputs.push(word);
        }
        let mut outputs = match finish_exact_box(outputs, roles.len()) {
            Ok(outputs) => outputs,
            Err(_) => {
                return Err(reject_pretransit_sources(
                    shared.take().expect("prepared sources remain live"),
                    FragmentHeapCopyRejection::Allocation,
                ));
            }
        };
        if shared
            .as_ref()
            .expect("prepared sources remain live")
            .is_empty()
        {
            drop(shared.take());
            return Ok(RegionSetOwnedTermCohortInstallCommit {
                rewritten_existing_roots: None,
                exported_roots: outputs,
                report: RegionSetFragmentInstallReport {
                    imported_allocation_words: 0,
                    exported_roots: 0,
                    replacement_young_binary_words: binary_vheap_base.young_binary_words,
                    replacement_old_binary_words: binary_vheap_base.old_binary_words,
                    imported_young_binary_words: 0,
                    imported_young_binary_leases: 0,
                    placed_in_fragment: false,
                },
                fragment_span: None,
                literal_area_admissions: Vec::new(),
                retirement_incident: false,
            });
        }

        let source_count = shared.as_ref().expect("prepared sources remain live").len();
        if let Err(rejection) =
            faults.check(OwnedTermImportBatchFaultPoint::BeforeSourceTransitScratch)
        {
            return Err(reject_pretransit_sources(
                shared.take().expect("prepared sources remain live"),
                rejection,
            ));
        }
        let mut transits = Vec::<FragmentHeapCopyTransit>::new();
        if transits.try_reserve_exact(source_count).is_err() {
            return Err(reject_pretransit_sources(
                shared.take().expect("prepared sources remain live"),
                FragmentHeapCopyRejection::Allocation,
            ));
        }
        if !has_exact_capacity(&transits, source_count) {
            return Err(reject_pretransit_sources(
                shared.take().expect("prepared sources remain live"),
                FragmentHeapCopyRejection::Allocation,
            ));
        }
        let mut remaining_sources = shared
            .take()
            .expect("prepared sources enter transit once")
            .into_vec()
            .into_iter();
        let mut source_ordinal = 0usize;
        while let Some(source) = remaining_sources.next() {
            source_ordinal = source_ordinal
                .checked_add(1)
                .expect("prepared source count remains bounded");
            if let Err(rejection) = faults.check(
                OwnedTermImportBatchFaultPoint::BeforeSourceAdmission(source_ordinal),
            ) {
                let current_incident = source.retire_contained();
                let previous_incident = transits.drain(..).fold(false, |incident, transit| {
                    transit.retire_contained() || incident
                });
                let remaining_incident = remaining_sources.fold(false, |incident, remaining| {
                    remaining.retire_contained() || incident
                });
                return Err(RegionSetFragmentInstallFailure {
                    rejection: map_fragment_install_rejection(rejection),
                    retirement_incident: current_incident
                        || previous_incident
                        || remaining_incident,
                });
            }
            let (_, binding) = match self.begin_fragment_heap_copy(lease) {
                Ok(pair) => pair,
                Err(rejection) => {
                    let terminal = source.reject_heap_copy_destination(rejection);
                    let previous_incident = transits.drain(..).fold(false, |incident, transit| {
                        transit.retire_contained() || incident
                    });
                    let remaining_incident =
                        remaining_sources.fold(false, |incident, remaining| {
                            let terminal = remaining.reject_heap_copy_destination(rejection);
                            terminal.retirement_panicked || incident
                        });
                    return Err(RegionSetFragmentInstallFailure {
                        rejection: RegionSetFragmentInstallRejection::TermDomain(rejection),
                        retirement_incident: terminal.retirement_panicked
                            || previous_incident
                            || remaining_incident,
                    });
                }
            };
            transits.push(source.into_import_heap_copy_transit(binding));
        }

        let identity = match self.root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(rejection) => {
                let retirement_incident = transits.into_iter().fold(false, |incident, transit| {
                    transit.retire_contained() || incident
                });
                return Err(RegionSetFragmentInstallFailure {
                    rejection: RegionSetFragmentInstallRejection::TermDomain(rejection),
                    retirement_incident,
                });
            }
        };
        for (index, root) in existing_roots.iter().copied().enumerate() {
            if let Err(rejection) = self.shallow_validate_root_word(&identity, root) {
                let retirement_incident = transits.into_iter().fold(false, |incident, transit| {
                    transit.retire_contained() || incident
                });
                return Err(RegionSetFragmentInstallFailure {
                    rejection: RegionSetFragmentInstallRejection::Root { index, rejection },
                    retirement_incident,
                });
            }
        }
        self.with_owned(|owner| {
            let compound_count = roles
                .iter()
                .filter(|role| matches!(role, PreparedOwnedTermImportRole::SharedRoot { .. }))
                .count();
            match owner.install_multi_fragment_copy_with_output_with_fragment_slot_and_ref_events(
                lease,
                existing_roots,
                transits,
                MultiFragmentOutputPlan::ExportSelectedRoots {
                    expected: compound_count,
                    incoming_message_copy,
                },
                binary_vheap_base,
                &faults,
                reserve_fragment_slot,
                prepare_fragment_span,
                ref_events,
                false,
            ) {
                Ok(success) => {
                    for (output, role) in outputs.iter_mut().zip(roles.iter()) {
                        if let PreparedOwnedTermImportRole::SharedRoot { source, root } = role {
                            let mut preceding = 0usize;
                            for (index, transit_root_count) in
                                success.source_root_counts.iter().copied().enumerate()
                            {
                                if index == *source {
                                    preceding = preceding
                                        .checked_add(*root)
                                        .expect("prepared role ordinal remains bounded");
                                    break;
                                }
                                preceding = preceding
                                    .checked_add(transit_root_count)
                                    .expect("prepared source root total remains bounded");
                            }
                            *output = success.exported_roots[preceding];
                        }
                    }
                    if let Some(refresh) = flat_merge {
                        refresh.refresh(&success.owner, lease, &success.existing_roots);
                    }
                    let result = Ok(RegionSetOwnedTermCohortInstallCommit {
                        rewritten_existing_roots: Some(success.existing_roots),
                        exported_roots: outputs,
                        report: RegionSetFragmentInstallReport {
                            imported_allocation_words: success.imported_allocation_words,
                            exported_roots: compound_count,
                            replacement_young_binary_words: success.replacement_young_binary_words,
                            replacement_old_binary_words: success.replacement_old_binary_words,
                            imported_young_binary_words: success.imported_binary_vheap.young_words,
                            imported_young_binary_leases: success
                                .imported_binary_vheap
                                .young_leases,
                            placed_in_fragment: success.placed_in_fragment,
                        },
                        fragment_span: success.fragment_span,
                        literal_area_admissions: success.literal_area_admissions,
                        retirement_incident: success.retirement_incident.is_some(),
                    });
                    (success.owner, result)
                }
                Err(failure) => {
                    let result = Err(RegionSetFragmentInstallFailure {
                        rejection: map_fragment_install_rejection(failure.rejection),
                        retirement_incident: failure.retirement_incident.is_some(),
                    });
                    (failure.owner, result)
                }
            }
        })
    }

    /// Install one whole typed mailbox cohort under this exact owner.
    ///
    /// Only compound Payload and SeqTraceLabel roles become selected Fragment
    /// exports. Inline roles are precomputed before any owner swap. A compound
    /// ReplyBody retained solely for io classification is never an export.
    #[doc(hidden)]
    pub fn install_detached_mailbox_cohort(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        cohort: RegionSetDetachedMailboxCohort,
        incoming_message_allocation: RegionSetIncomingMessageAllocation,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<RegionSetDetachedMailboxInstallCommit, RegionSetFragmentInstallFailure> {
        let RegionSetDetachedMailboxCohort {
            fragment,
            report: _detach_report,
            payload,
            live_label,
        } = cohort;
        let inline_word = |role: &RegionSetDetachedMessageRole| match role {
            RegionSetDetachedMessageRole::Inline(DetachedInlineTerm::Small(value)) => {
                self.small_word(*value).map(Some)
            }
            RegionSetDetachedMessageRole::Inline(DetachedInlineTerm::Atom(atom)) => {
                self.atom_word(atom).map(Some)
            }
            RegionSetDetachedMessageRole::Inline(DetachedInlineTerm::EmptyTuple) => {
                Ok(Some(ExecutionWord::empty_tuple()))
            }
            RegionSetDetachedMessageRole::Inline(DetachedInlineTerm::Nil) => {
                Ok(Some(self.nil_word()))
            }
            RegionSetDetachedMessageRole::FragmentRoot(_) => Ok(None),
        };
        let payload_inline =
            inline_word(&payload).map_err(|_| RegionSetFragmentInstallFailure {
                rejection: RegionSetFragmentInstallRejection::OwnerStorageInvariant,
                retirement_incident: false,
            })?;
        let live_label_inline = live_label
            .as_ref()
            .map(inline_word)
            .transpose()
            .map_err(|_| RegionSetFragmentInstallFailure {
                rejection: RegionSetFragmentInstallRejection::OwnerStorageInvariant,
                retirement_incident: false,
            })?
            .flatten();
        let payload_fragment = match payload {
            RegionSetDetachedMessageRole::FragmentRoot(index) => Some(index),
            RegionSetDetachedMessageRole::Inline(_) => None,
        };
        let live_label_fragment = match live_label {
            Some(RegionSetDetachedMessageRole::FragmentRoot(index)) => Some(index),
            Some(RegionSetDetachedMessageRole::Inline(_)) | None => None,
        };
        let compound_count =
            usize::from(payload_fragment.is_some()) + usize::from(live_label_fragment.is_some());
        if compound_count == 0 {
            drop(fragment);
            return Ok(RegionSetDetachedMailboxInstallCommit {
                rewritten_existing_roots: None,
                payload_root: payload_inline
                    .expect("an all-inline mailbox cohort owns an inline payload"),
                live_label_root: live_label_inline,
                report: RegionSetFragmentInstallReport {
                    imported_allocation_words: 0,
                    exported_roots: 0,
                    replacement_young_binary_words: binary_vheap_base.young_binary_words,
                    replacement_old_binary_words: binary_vheap_base.old_binary_words,
                    imported_young_binary_words: 0,
                    imported_young_binary_leases: 0,
                    placed_in_fragment: false,
                },
                retirement_incident: false,
            });
        }
        let selected = fragment
            .expect("a compound mailbox role retains one Fragment")
            .into_message_root_batch(payload_fragment, live_label_fragment)
            .expect("typed mailbox roles remain resolvable in their exact Fragment");
        let transit = self
            .prepare_selected_fragment_batch_heap_copy_transit(lease, selected)
            .map_err(|failure| RegionSetFragmentInstallFailure {
                rejection: map_fragment_install_rejection(failure.rejection),
                retirement_incident: failure.retirement_incident.is_some(),
            })?;
        let commit = self.install_fragment_transit_inner(
            lease,
            existing_roots,
            transit,
            compound_count,
            binary_vheap_base,
            None,
            Some(incoming_message_allocation),
            FragmentHeapCopyFaultSelector::default(),
        )?;
        let mut exports = commit.exported_roots.iter().copied();
        let payload_root = match payload_fragment {
            Some(_) => exports
                .next()
                .expect("the selected payload role has one exported root"),
            None => payload_inline.expect("the payload role is inline"),
        };
        let live_label_root = match live_label_fragment {
            Some(_) => Some(
                exports
                    .next()
                    .expect("the selected live-label role has one exported root"),
            ),
            None => live_label_inline,
        };
        assert!(
            exports.next().is_none(),
            "typed mailbox selection consumes every exported role exactly once"
        );
        Ok(RegionSetDetachedMailboxInstallCommit {
            rewritten_existing_roots: Some(commit.rewritten_existing_roots),
            payload_root,
            live_label_root,
            report: commit.report,
            retirement_incident: commit.retirement_incident,
        })
    }
}
