//! Installing module literals, owned terms, cohorts and fragments into a process scope.

use super::scope_build::commit_shared_literal_area_admissions;
use super::*;

impl ProcessTermScope<'_> {
    /// Prepare one complete stopped root inventory for atomic Fragment import.
    ///
    /// Preparation consumes no Fragment. The caller retains its staged source
    /// until this method has validated the exact owner-bound inventory and
    /// reserved all root-value scratch. The returned move-only installer is
    /// the sole ProcessHeap path to the RegionSet batch-import kernel.
    ///
    /// # Errors
    ///
    /// Returns a term-domain, inventory, or scratch-allocation failure before
    /// any staged Fragment source is consumed.
    pub fn prepare_fragment_root_install<'heap, 'roots, InventoryError>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionFragmentInstaller<'heap, 'roots>,
        ProcessRegionFragmentInstallPreparationFailure<InventoryError>,
    > {
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionFragmentInstallPreparationFailure::TermDomain)?;
        if self.is_encode_fenced() {
            return Err(ProcessRegionFragmentInstallPreparationFailure::EncodeFenced);
        }
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let roots = build(&mut admission)
            .map_err(ProcessRegionFragmentInstallPreparationFailure::Inventory)?;
        drop(admission);

        let root_words = exact_root_scratch(roots.len(), roots.iter())
            .ok_or(ProcessRegionFragmentInstallPreparationFailure::RootScratchAllocationFailure)?;
        Ok(ProcessRegionFragmentInstaller {
            heap: self.reborrow(),
            lease,
            roots,
            root_words: root_words.into_boxed_slice(),
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Prepare one same-VM owned value and the complete destination roots.
    ///
    /// The destination atom resolver is called exactly once for an atom and
    /// never for a small integer, nil, or shared Fragment root. Resolution,
    /// root validation, and all root scratch allocation finish before the
    /// returned installer may enter Fragment heap-copy transit.
    ///
    /// # Errors
    ///
    /// Returns a typed source-preparation, inventory, root-validation, or
    /// scratch-allocation failure before Fragment transit begins.
    pub fn prepare_same_vm_owned_term_install<'heap, 'roots, InventoryError, ResolveError>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        owned: OwnedTerm,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionOwnedTermInstaller<'heap, 'roots>,
        ProcessRegionOwnedTermInstallPreparationFailure<InventoryError, ResolveError>,
    > {
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionOwnedTermInstallPreparationFailure::TermDomain)?;
        let prepared = owned
            .prepare_same_vm_process_install(resolve_atom)
            .map_err(ProcessRegionOwnedTermInstallPreparationFailure::OwnedTerm)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let roots = build(&mut admission)
            .map_err(ProcessRegionOwnedTermInstallPreparationFailure::Inventory)?;
        drop(admission);

        let root_words = exact_root_scratch(roots.len(), roots.iter())
            .ok_or(ProcessRegionOwnedTermInstallPreparationFailure::RootScratchAllocationFailure)?;
        Ok(ProcessRegionOwnedTermInstaller {
            inner: ProcessRegionFragmentInstaller {
                heap: self.reborrow(),
                lease,
                roots,
                root_words: root_words.into_boxed_slice(),
                _thread_bound: core::marker::PhantomData,
            },
            prepared,
        })
    }

    /// Consume qualified immediate literals without constructing a root inventory.
    ///
    /// `Ok(Ok(cohort))` retains only nonmoving immediate results. A compound
    /// batch returns as `Ok(Err(batch))` for the complete-inventory installer.
    /// Heap storage, binary accounting, and every existing root stay unchanged.
    ///
    /// # Errors
    ///
    /// Returns the original immediate batch beside its typed refusal.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "nested results distinguish ready output, unchanged fallback batch, and refusal retaining the original batch"
    )]
    pub fn try_install_inline_module_literal_batch(
        &self,
        lease: &SchedulerTermLease,
        prepared: PreparedModuleLiteralValueBatch,
    ) -> Result<
        Result<ProcessBuiltTermCohort, PreparedModuleLiteralValueBatch>,
        (
            PreparedModuleLiteralValueBatch,
            RegionSetFragmentInstallFailure,
        ),
    > {
        self.region
            .owner()
            .try_install_prepared_inline_module_literal_batch(lease, prepared)
            .map(|result| {
                result.map(|words| ProcessBuiltTermCohort {
                    words: dreamvm_term::RegionSetTermBuildOutputs::from_vec(words.into_vec()),
                    literal_area_admissions: None,
                    _thread_bound: core::marker::PhantomData,
                })
            })
    }

    /// Reuse ordered borrowed activated literals without preparing import owners.
    ///
    /// `select` must lend the same ordered selection on every call.
    ///
    /// # Errors
    /// Returns an unchanged-owner qualification, publication or storage refusal.
    #[doc(hidden)]
    pub fn try_reuse_activated_module_literals<'activation>(
        &self,
        lease: &SchedulerTermLease,
        count: usize,
        select: impl FnMut(
            usize,
        ) -> Result<
            dreamvm_term::ActivatedModuleLiteralSelection<'activation>,
            dreamvm_term::ModuleLiteralValueBatchPreparationRejection,
        >,
        charge: impl FnMut(usize),
    ) -> Result<Option<ProcessBuiltTermCohort>, RegionSetFragmentInstallFailure> {
        self.region
            .owner()
            .try_reuse_activated_module_literals(lease, count, select, charge)
            .map(|words| {
                words.map(|words| ProcessBuiltTermCohort {
                    words: dreamvm_term::RegionSetTermBuildOutputs::from_vec(words.into_vec()),
                    literal_area_admissions: None,
                    _thread_bound: core::marker::PhantomData,
                })
            })
    }

    /// Detach a small tree-shaped message into one `OriginAllocator`-attributed box.
    #[doc(hidden)]
    #[must_use]
    pub fn try_detach_portable_small_message(
        &self,
        lease: &SchedulerTermLease,
        root: ExecutionWord,
    ) -> Option<dreamvm_term::PortableSmallMessage> {
        self.region
            .owner()
            .try_detach_portable_small_message(lease, root)
    }

    /// Install a portable message into a fitting Heap or Fragment Young tail.
    ///
    /// Immediates require no Fragment slot, regardless of placement. A physical
    /// capacity miss returns `Ok(None)` without admitting roots or reserving a
    /// slot, so the caller can prepare its ordinary moving fallback.
    ///
    /// # Errors
    /// Returns an encode-fence or Fragment-slot refusal without mutation, or
    /// the term owner's destination/storage failure. The message stays borrowed.
    #[doc(hidden)]
    pub fn try_install_portable_small_message_with_fragment_slot(
        &mut self,
        lease: &SchedulerTermLease,
        message: &dreamvm_term::PortableSmallMessage,
        allocation: Option<dreamvm_term::RegionSetIncomingMessageAllocation>,
        mut reserve_fragment_slot: impl FnMut() -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
        ref_events: Option<&mut dyn FnMut([u32; 3])>,
    ) -> Result<Option<ProcessBuiltTerm>, crate::PortableSmallMessageInstallError> {
        if self.is_encode_fenced() {
            return Err(crate::PortableSmallMessageInstallError::EncodeFenced);
        }
        let base = self.policy.region_set_binary_vheap_base();
        let mut slot_refused = false;
        let installed = self
            .region
            .owner_mut()
            .try_install_portable_small_message_with_fragment_slot(
                lease,
                message,
                allocation,
                base,
                || reserve_fragment_slot().inspect_err(|_| slot_refused = true),
                ref_events,
            )
            .map_err(|failure| {
                if slot_refused {
                    crate::PortableSmallMessageInstallError::FragmentSlotRefused
                } else {
                    crate::PortableSmallMessageInstallError::Install(failure)
                }
            })?;
        if let Some(commit) = &installed {
            self.policy
                .settle_region_set_install_report(&RegionSetFragmentInstallReport {
                    imported_allocation_words: commit.allocation_words,
                    exported_roots: 1,
                    replacement_young_binary_words: commit.replacement_young_binary_words,
                    replacement_old_binary_words: commit.replacement_old_binary_words,
                    imported_young_binary_words: 0,
                    imported_young_binary_leases: 0,
                    placed_in_fragment: commit.fragment_span.is_some(),
                });
        }
        Ok(installed.map(|commit| ProcessBuiltTerm {
            word: commit.exported_root,
            fragment_words: commit.fragment_words,
            fragment_span: commit.fragment_span,
            cohort_outputs: None,
            literal_area_admissions: None,
            _thread_bound: core::marker::PhantomData,
        }))
    }

    /// Install a fitting tuple/cons and empty-map literal cohort without moving roots.
    ///
    /// The exact prepared batch is returned on a shape or capacity miss. Only
    /// its complete-root fallback may move storage; ready values retain the
    /// ordinary opaque, thread-bound publication cohort.
    /// The callback charges sealed source extents before graph preparation.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "ready, fallback, and retained refusal carry distinct ownership"
    )]
    pub fn try_install_direct_module_literal_batch(
        &mut self,
        lease: &SchedulerTermLease,
        prepared: PreparedModuleLiteralValueBatch,
        charge: impl FnMut(usize),
    ) -> Result<
        Result<ProcessBuiltTermCohort, PreparedModuleLiteralValueBatch>,
        (
            PreparedModuleLiteralValueBatch,
            RegionSetFragmentInstallFailure,
        ),
    > {
        let literal_area_admission_cell = match self
            .prepare_shared_literal_area_admissions(prepared.may_admit_literal_area_admissions())
        {
            Ok(cell) => cell,
            Err(failure) => return Err((prepared, failure)),
        };
        let base = self.policy.region_set_binary_vheap_base();
        let commit = self
            .region
            .owner_mut()
            .try_install_prepared_direct_module_literal_batch(lease, prepared, base, charge)?;
        match commit {
            Ok(commit) => {
                debug_assert!(commit.rewritten_existing_roots.is_none());
                self.policy.settle_region_set_install_report(&commit.report);
                Ok(Ok(ProcessBuiltTermCohort {
                    words: dreamvm_term::RegionSetTermBuildOutputs::from_vec(
                        commit.exported_roots.into_vec(),
                    ),
                    literal_area_admissions: commit_shared_literal_area_admissions(
                        literal_area_admission_cell,
                        commit.literal_area_admissions,
                    ),
                    _thread_bound: core::marker::PhantomData,
                }))
            }
            Err(prepared) => Ok(Err(prepared)),
        }
    }

    /// Prepare one ordered activated-module value batch and the complete
    /// destination root inventory.
    ///
    /// VM qualification, exact activation/backing/root grouping, map-lineage
    /// validation, and root scratch allocation all finish before the returned
    /// installer may enter Fragment transit. The installer owns its output
    /// cohort and accepts no caller-provided word slots.
    ///
    /// # Errors
    ///
    /// Returns a typed batch qualification, lineage, inventory,
    /// root-validation, or scratch-allocation failure before transit begins.
    pub fn prepare_same_vm_module_literal_batch_install<'heap, 'roots, InventoryError>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        prepared: PreparedModuleLiteralValueBatch,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionModuleLiteralBatchInstaller<'heap, 'roots>,
        ProcessRegionModuleLiteralBatchInstallPreparationFailure<InventoryError>,
    > {
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionModuleLiteralBatchInstallPreparationFailure::TermDomain)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let roots = build(&mut admission)
            .map_err(ProcessRegionModuleLiteralBatchInstallPreparationFailure::Inventory)?;
        drop(admission);

        let root_words = exact_root_scratch(roots.len(), roots.iter()).ok_or(
            ProcessRegionModuleLiteralBatchInstallPreparationFailure::RootScratchAllocationFailure,
        )?;
        Ok(ProcessRegionModuleLiteralBatchInstaller {
            inner: ProcessRegionFragmentInstaller {
                heap: self.reborrow(),
                lease,
                roots,
                root_words: root_words.into_boxed_slice(),
                _thread_bound: core::marker::PhantomData,
            },
            prepared,
        })
    }

    /// Prepare one ordered owned-value cohort and its complete destination roots.
    ///
    /// The unpublished output slots are joined during preparation, so arity,
    /// atom resolution, root validation, and root scratch allocation all
    /// complete before the optional shared Fragment enters transit. Compound
    /// values must share one backing and commit through one copy plan.
    ///
    /// # Errors
    ///
    /// Returns a typed cohort, atom-resolution, output-arity, inventory,
    /// root-validation, or scratch-allocation failure before transit begins.
    pub fn prepare_same_vm_owned_term_cohort_install<
        'heap,
        'roots,
        'outputs,
        InventoryError,
        ResolveError,
    >(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        owned: OwnedTermCohort,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        output_slots: &'outputs mut [ExecutionWord],
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionOwnedTermCohortInstaller<'heap, 'roots, 'outputs>,
        ProcessRegionOwnedTermCohortInstallPreparationFailure<InventoryError, ResolveError>,
    > {
        if owned.len() != output_slots.len() {
            return Err(
                ProcessRegionOwnedTermCohortInstallPreparationFailure::OutputArity {
                    expected: owned.len(),
                    observed: output_slots.len(),
                },
            );
        }
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionOwnedTermCohortInstallPreparationFailure::TermDomain)?;
        let prepared = owned
            .prepare_same_vm_process_cohort_install(resolve_atom)
            .map_err(ProcessRegionOwnedTermCohortInstallPreparationFailure::OwnedTerm)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let roots = build(&mut admission)
            .map_err(ProcessRegionOwnedTermCohortInstallPreparationFailure::Inventory)?;
        drop(admission);

        let root_words = exact_root_scratch(roots.len(), roots.iter()).ok_or(
            ProcessRegionOwnedTermCohortInstallPreparationFailure::RootScratchAllocationFailure,
        )?;
        Ok(ProcessRegionOwnedTermCohortInstaller {
            inner: ProcessRegionFragmentInstaller {
                heap: self.reborrow(),
                lease,
                roots,
                root_words: root_words.into_boxed_slice(),
                _thread_bound: core::marker::PhantomData,
            },
            prepared,
            output_slots,
        })
    }

    /// Prepare one guarded staged-signal cohort after complete root admission.
    ///
    /// Unlike the general owned-cohort entry point, this purpose-specific
    /// scheduler seam leaves `owned` in its caller-owned option until holder
    /// admission and exact root scratch have succeeded. A temporary holder or
    /// allocation failure can therefore restore the same move-only signal at
    /// the stable producer front. Qualification consumes the source only after
    /// those retryable steps, so its failures remain one-way source failures.
    #[doc(hidden)]
    pub fn prepare_guarded_owned_term_cohort_install<
        'heap,
        'roots,
        'outputs,
        InventoryError,
        ResolveError,
    >(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        owned: &mut Option<OwnedTermCohort>,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        output_slots: &'outputs mut [ExecutionWord],
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionOwnedTermCohortInstaller<'heap, 'roots, 'outputs>,
        ProcessRegionOwnedTermCohortInstallPreparationFailure<InventoryError, ResolveError>,
    > {
        let expected = owned.as_ref().map_or(0, OwnedTermCohort::len);
        if expected != output_slots.len() {
            return Err(
                ProcessRegionOwnedTermCohortInstallPreparationFailure::OutputArity {
                    expected,
                    observed: output_slots.len(),
                },
            );
        }
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionOwnedTermCohortInstallPreparationFailure::TermDomain)?;
        if self.is_encode_fenced() {
            return Err(ProcessRegionOwnedTermCohortInstallPreparationFailure::EncodeFenced);
        }
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let roots = build(&mut admission)
            .map_err(ProcessRegionOwnedTermCohortInstallPreparationFailure::Inventory)?;
        drop(admission);

        #[cfg(test)]
        if FAIL_NEXT_GUARDED_ROOT_SCRATCH.with(|fail| fail.replace(false)) {
            return Err(
                ProcessRegionOwnedTermCohortInstallPreparationFailure::RootScratchAllocationFailure,
            );
        }
        let root_words = exact_root_scratch(roots.len(), roots.iter()).ok_or(
            ProcessRegionOwnedTermCohortInstallPreparationFailure::RootScratchAllocationFailure,
        )?;

        let prepared = owned
            .take()
            .expect("a guarded signal source remains owned until admission")
            .prepare_same_vm_process_cohort_install(resolve_atom)
            .map_err(ProcessRegionOwnedTermCohortInstallPreparationFailure::OwnedTerm)?;
        Ok(ProcessRegionOwnedTermCohortInstaller {
            inner: ProcessRegionFragmentInstaller {
                heap: self.reborrow(),
                lease,
                roots,
                root_words: root_words.into_boxed_slice(),
                _thread_bound: core::marker::PhantomData,
            },
            prepared,
            output_slots,
        })
    }

    /// Attempt an ordinary owned inbox cohort using only nonmoving tail storage.
    ///
    /// A miss retains the original cohort for complete-root guarded installation.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "source qualification and copy refusal preserve distinct original errors"
    )]
    pub fn try_install_nonmoving_owned_inbox_cohort<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        owned: &mut Option<OwnedTermCohort>,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        output_slots: &mut [ExecutionWord],
    ) -> Result<
        Result<Option<ProcessRegionOwnedTermCohortInstallCommit>, RegionSetFragmentInstallFailure>,
        dreamvm_term::OwnedTermImportBatchPreparationRejection<ResolveError>,
    > {
        if owned.as_ref().map_or(0, OwnedTermCohort::len) != output_slots.len() {
            return Ok(Ok(None));
        }
        if self.is_encode_fenced() {
            return Ok(Ok(None));
        }
        let base = self.policy.region_set_binary_vheap_base();
        match self
            .region
            .owner_mut()
            .try_install_same_vm_owned_term_cohort(lease, owned, resolve_atom, base, output_slots)?
        {
            Ok(Some((report, retirement_incident, literal_area_admissions))) => {
                self.policy.settle_region_set_install_report(&report);
                Ok(Ok(Some(ProcessRegionOwnedTermCohortInstallCommit {
                    report,
                    fragment_words: 0,
                    fragment_span: None,
                    retirement_incident,
                    literal_area_admissions,
                })))
            }
            Ok(None) => Ok(Ok(None)),
            Err(failure) => Ok(Err(failure)),
        }
    }

    /// Attempt an ordinary owned inbox batch using only nonmoving tail storage.
    ///
    /// A miss retains the original batch for complete-root guarded installation.
    /// Ready results have committed the tail, but remain unpublished inbox values.
    ///
    /// # Errors
    ///
    /// Source qualification and copy refusals preserve the original batch.
    ///
    /// # Panics
    ///
    /// Panics if `owned` lacks its original batch and `output_slots` is empty.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "source qualification and copy refusal preserve distinct original errors"
    )]
    pub fn try_install_nonmoving_owned_inbox_batch<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        owned: &mut Option<Vec<OwnedTerm>>,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        output_slots: &mut [ExecutionWord],
    ) -> Result<
        Result<Option<ProcessRegionOwnedTermCohortInstallCommit>, RegionSetFragmentInstallFailure>,
        dreamvm_term::OwnedTermImportBatchPreparationRejection<ResolveError>,
    > {
        if owned.as_ref().map_or(0, Vec::len) != output_slots.len() {
            return Ok(Ok(None));
        }
        // A placement miss leaves every original source and output slot intact.
        // The guarded fallback carries the typed fence refusal before transit.
        if self.is_encode_fenced() {
            return Ok(Ok(None));
        }
        let base = self.policy.region_set_binary_vheap_base();
        match self
            .region
            .owner_mut()
            .try_install_same_vm_owned_term_import_batch(lease, owned, resolve_atom, base)?
        {
            Ok(Some(commit)) => {
                debug_assert!(commit.rewritten_existing_roots.is_none());
                self.policy.settle_region_set_install_report(&commit.report);
                output_slots.copy_from_slice(&commit.exported_roots);
                Ok(Ok(Some(ProcessRegionOwnedTermCohortInstallCommit {
                    report: commit.report,
                    fragment_words: 0,
                    fragment_span: None,
                    retirement_incident: commit.retirement_incident,
                    literal_area_admissions: commit.literal_area_admissions,
                })))
            }
            Ok(None) => Ok(Ok(None)),
            Err(failure) => Ok(Err(failure)),
        }
    }

    /// Attempt an incoming Message copy before admitting moving roots.
    ///
    /// The original receiver's optional fit controls placement independently
    /// of Message copy purpose. A miss preserves the same roles for guarded
    /// installation, including off-heap messages and activated literals.
    ///
    /// # Errors
    ///
    /// Source qualification and copy refusals preserve the original batch.
    ///
    /// # Panics
    ///
    /// Panics if `owned` lacks its original batch and `output_slots` is empty.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "source qualification and copy refusal preserve distinct original errors"
    )]
    pub fn try_install_nonmoving_incoming_message_batch<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        owned: &mut Option<Vec<OwnedTerm>>,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        allocation: Option<dreamvm_term::RegionSetIncomingMessageAllocation>,
        output_slots: &mut [ExecutionWord],
    ) -> Result<
        Result<Option<ProcessRegionOwnedTermCohortInstallCommit>, RegionSetFragmentInstallFailure>,
        dreamvm_term::OwnedTermImportBatchPreparationRejection<ResolveError>,
    > {
        self.try_install_nonmoving_incoming_message_batch_with_fragment_slot(
            lease,
            owned,
            resolve_atom,
            allocation,
            output_slots,
            || Ok(()),
        )
    }

    /// Attempt an incoming copy while reserving exact matched-fragment
    /// custody only when the prepared term copy selects Fragment placement.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "source qualification and copy refusal preserve distinct original errors"
    )]
    pub fn try_install_nonmoving_incoming_message_batch_with_fragment_slot<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        owned: &mut Option<Vec<OwnedTerm>>,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        allocation: Option<dreamvm_term::RegionSetIncomingMessageAllocation>,
        output_slots: &mut [ExecutionWord],
        reserve_fragment_slot: impl FnMut() -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<
        Result<Option<ProcessRegionOwnedTermCohortInstallCommit>, RegionSetFragmentInstallFailure>,
        dreamvm_term::OwnedTermImportBatchPreparationRejection<ResolveError>,
    > {
        self.try_install_nonmoving_incoming_message_batch_with_fragment_slot_and_ref_events(
            lease,
            owned,
            resolve_atom,
            allocation,
            output_slots,
            reserve_fragment_slot,
            None,
        )
    }

    /// Observe ordinary internal references in the incoming payload when needed.
    ///
    /// Events belong to a caller-owned provisional scan, committed only with
    /// mailbox publication. `None` preserves the ordinary copy fast path.
    ///
    /// # Errors
    /// Returns original source or prepublication copy refusal.
    #[doc(hidden)]
    #[allow(clippy::type_complexity, clippy::too_many_arguments)]
    pub fn try_install_nonmoving_incoming_message_batch_with_fragment_slot_and_ref_events<
        ResolveError,
    >(
        &mut self,
        lease: &SchedulerTermLease,
        owned: &mut Option<Vec<OwnedTerm>>,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        allocation: Option<dreamvm_term::RegionSetIncomingMessageAllocation>,
        output_slots: &mut [ExecutionWord],
        reserve_fragment_slot: impl FnMut() -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
        ref_events: Option<&mut dyn FnMut([u32; 3])>,
    ) -> Result<
        Result<Option<ProcessRegionOwnedTermCohortInstallCommit>, RegionSetFragmentInstallFailure>,
        dreamvm_term::OwnedTermImportBatchPreparationRejection<ResolveError>,
    > {
        if owned.as_ref().map_or(0, Vec::len) != output_slots.len() {
            return Ok(Ok(None));
        }
        // A placement miss leaves every original source and output slot intact.
        // The guarded fallback carries the typed fence refusal before transit.
        if self.is_encode_fenced() {
            return Ok(Ok(None));
        }
        let base = self.policy.region_set_binary_vheap_base();
        let installed = if let Some(ref_events) = ref_events {
            self.region
                .owner_mut()
                .try_install_same_vm_incoming_message_batch_with_fragment_slot_and_ref_events(
                    lease,
                    owned,
                    resolve_atom,
                    allocation,
                    base,
                    reserve_fragment_slot,
                    ref_events,
                )?
        } else {
            self.region
                .owner_mut()
                .try_install_same_vm_incoming_message_batch_with_fragment_slot(
                    lease,
                    owned,
                    resolve_atom,
                    allocation,
                    base,
                    reserve_fragment_slot,
                )?
        };
        match installed {
            Ok(Some(commit)) => {
                debug_assert!(commit.rewritten_existing_roots.is_none());
                self.policy.settle_region_set_install_report(&commit.report);
                output_slots.copy_from_slice(&commit.exported_roots);
                let fragment_words = if commit.report.placed_in_fragment {
                    commit.report.imported_allocation_words
                } else {
                    0
                };
                Ok(Ok(Some(ProcessRegionOwnedTermCohortInstallCommit {
                    report: commit.report,
                    fragment_words,
                    fragment_span: commit.fragment_span,
                    retirement_incident: commit.retirement_incident,
                    literal_area_admissions: commit.literal_area_admissions,
                })))
            }
            Ok(None) => Ok(Ok(None)),
            Err(failure) => Ok(Err(failure)),
        }
    }

    /// Prepare one guarded independently backed owned-value import batch.
    ///
    /// Holder admission and exact root scratch complete while `owned` remains
    /// in caller-owned storage. A temporary holder or scratch-allocation
    /// failure can therefore restore the same move-only values at the stable
    /// producer front. Borrowed batch qualification retains those originals
    /// through copy planning and fragment-slot admission. The caller retires
    /// them only after successful publication.
    #[doc(hidden)]
    pub fn prepare_guarded_owned_term_import_batch_install<
        'heap,
        'roots,
        'outputs,
        InventoryError,
        ResolveError,
    >(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        owned: &mut Option<Vec<OwnedTerm>>,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        output_slots: &'outputs mut [ExecutionWord],
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionOwnedTermImportBatchInstaller<'heap, 'roots, 'outputs>,
        ProcessRegionOwnedTermImportBatchInstallPreparationFailure<InventoryError, ResolveError>,
    > {
        let expected = owned.as_ref().map_or(0, Vec::len);
        if expected != output_slots.len() {
            return Err(
                ProcessRegionOwnedTermImportBatchInstallPreparationFailure::OutputArity {
                    expected,
                    observed: output_slots.len(),
                },
            );
        }
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionOwnedTermImportBatchInstallPreparationFailure::TermDomain)?;
        if self.is_encode_fenced() {
            return Err(ProcessRegionOwnedTermImportBatchInstallPreparationFailure::EncodeFenced);
        }
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let roots = build(&mut admission)
            .map_err(ProcessRegionOwnedTermImportBatchInstallPreparationFailure::Inventory)?;
        drop(admission);

        #[cfg(test)]
        if FAIL_NEXT_GUARDED_ROOT_SCRATCH.with(|fail| fail.replace(false)) {
            return Err(
                ProcessRegionOwnedTermImportBatchInstallPreparationFailure::RootScratchAllocationFailure,
            );
        }
        let root_words = exact_root_scratch(roots.len(), roots.iter()).ok_or(ProcessRegionOwnedTermImportBatchInstallPreparationFailure::RootScratchAllocationFailure)?;

        let prepared = OwnedTerm::prepare_same_vm_process_import_batch_borrowed(
            owned
                .as_deref()
                .expect("a guarded import batch remains owned until admission"),
            resolve_atom,
        )
        .map_err(ProcessRegionOwnedTermImportBatchInstallPreparationFailure::OwnedTerm)?;
        Ok(ProcessRegionOwnedTermImportBatchInstaller {
            inner: ProcessRegionFragmentInstaller {
                heap: self.reborrow(),
                lease,
                roots,
                root_words: root_words.into_boxed_slice(),
                _thread_bound: core::marker::PhantomData,
            },
            prepared,
            output_slots,
        })
    }

    /// Validate that the resident inbox heap belongs to the active scheduler
    /// term domain without enumerating execution roots.
    ///
    /// Rootless identity and timer-arm signals allocate nothing, move nothing,
    /// and import zero heap words, so validating domain membership in `O(1)`
    /// preserves the exact domain guard without walking `O(|StackRoots|)`.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn validate_guarded_resident_inbox_domain(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<(), ()> {
        self.region
            .owner()
            .root_scan_identity(lease)
            .map(|_| ())
            .map_err(|_| ())
    }

    /// Admit complete roots for one rootless resident-inbox publication.
    ///
    /// This purpose-bound seam performs no collection, allocation, or source
    /// transit. It exists so an identity signal retains the same complete
    /// owner-qualified inventory through its allocation-free publication as a
    /// rooted message or signal installation.
    #[doc(hidden)]
    pub fn admit_guarded_resident_inbox_roots<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<Rootset<'roots>, ProcessRegionFragmentInstallPreparationFailure<InventoryError>>
    {
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionFragmentInstallPreparationFailure::TermDomain)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        build(&mut admission).map_err(ProcessRegionFragmentInstallPreparationFailure::Inventory)
    }

    /// Prepare one independently backed owned-value import batch and complete
    /// destination inventory.
    ///
    /// The output slots are unpublished and excluded from `build`. Atom
    /// resolution, source grouping, output arity, root validation, and exact
    /// root scratch all complete before any Fragment source enters transit.
    ///
    /// # Errors
    ///
    /// Returns a typed batch grouping, atom-resolution, output-arity,
    /// inventory, root-validation, or allocation failure before transit.
    pub fn prepare_same_vm_owned_term_import_batch_install<
        'heap,
        'roots,
        'outputs,
        InventoryError,
        ResolveError,
    >(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        owned: Vec<OwnedTerm>,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        output_slots: &'outputs mut [ExecutionWord],
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionOwnedTermImportBatchInstaller<'heap, 'roots, 'outputs>,
        ProcessRegionOwnedTermImportBatchInstallPreparationFailure<InventoryError, ResolveError>,
    > {
        if owned.len() != output_slots.len() {
            return Err(
                ProcessRegionOwnedTermImportBatchInstallPreparationFailure::OutputArity {
                    expected: owned.len(),
                    observed: output_slots.len(),
                },
            );
        }
        let identity = self
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessRegionOwnedTermImportBatchInstallPreparationFailure::TermDomain)?;
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(owned, resolve_atom)
            .map_err(ProcessRegionOwnedTermImportBatchInstallPreparationFailure::OwnedTerm)?;
        let mut admission =
            ProcessRegionRootAdmission::new(self.region.root_admission_view(), identity);
        let roots = build(&mut admission)
            .map_err(ProcessRegionOwnedTermImportBatchInstallPreparationFailure::Inventory)?;
        drop(admission);

        let root_words = exact_root_scratch(roots.len(), roots.iter()).ok_or(ProcessRegionOwnedTermImportBatchInstallPreparationFailure::RootScratchAllocationFailure)?;
        Ok(ProcessRegionOwnedTermImportBatchInstaller {
            inner: ProcessRegionFragmentInstaller {
                heap: self.reborrow(),
                lease,
                roots,
                root_words: root_words.into_boxed_slice(),
                _thread_bound: core::marker::PhantomData,
            },
            prepared,
            output_slots,
        })
    }
}

/// Preparation failure before a same-VM owned value can enter a process.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionOwnedTermInstallPreparationFailure<InventoryError, ResolveError> {
    /// The scheduler lease does not name the process owner domain.
    TermDomain(TermDomainClockRejection),
    /// Portable atom preparation rejected before root inventory construction.
    OwnedTerm(OwnedTermInstallPreparationRejection<ResolveError>),
    /// The exact holder inventory rejected before heap-copy transit.
    Inventory(InventoryError),
    /// Root-value scratch allocation failed before heap-copy transit.
    RootScratchAllocationFailure,
}

/// Preparation failure before an activated-literal batch can enter one
/// process transaction.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionModuleLiteralBatchInstallPreparationFailure<InventoryError> {
    /// The scheduler lease does not name the process owner domain.
    TermDomain(TermDomainClockRejection),
    /// Exact value qualification, grouping, or map lineage rejected.
    Literal(ModuleLiteralValueBatchPreparationRejection),
    /// The exact holder inventory rejected before heap-copy transit.
    Inventory(InventoryError),
    /// Root-value scratch allocation failed before heap-copy transit.
    RootScratchAllocationFailure,
}

/// Preparation failure before an owned-value cohort enters one process.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionOwnedTermCohortInstallPreparationFailure<InventoryError, ResolveError> {
    /// The destination retains an encode read claim; original sources remain owned.
    EncodeFenced,
    /// The scheduler lease does not name the process owner domain.
    TermDomain(TermDomainClockRejection),
    /// Owned-value preparation rejected before root inventory construction.
    OwnedTerm(OwnedTermCohortPreparationRejection<ResolveError>),
    /// The unpublished destination slot cohort has a different arity.
    OutputArity {
        /// Number of values supplied by the completion.
        expected: usize,
        /// Number of unpublished destination slots supplied by the caller.
        observed: usize,
    },
    /// The exact holder inventory rejected before heap-copy transit.
    Inventory(InventoryError),
    /// Root-value scratch allocation failed before heap-copy transit.
    RootScratchAllocationFailure,
}

/// Preparation failure before an independently backed owned-value batch enters
/// one process transaction.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionOwnedTermImportBatchInstallPreparationFailure<InventoryError, ResolveError> {
    /// The destination retains an encode read claim; original sources remain owned.
    EncodeFenced,
    /// The scheduler lease does not name the process owner domain.
    TermDomain(TermDomainClockRejection),
    /// Owned-value source preparation rejected before root enumeration.
    OwnedTerm(OwnedTermImportBatchPreparationRejection<ResolveError>),
    /// The unpublished destination slot cohort has a different arity.
    OutputArity { expected: usize, observed: usize },
    /// The exact holder inventory rejected before source transit.
    Inventory(InventoryError),
    /// Root-value scratch allocation failed before source transit.
    RootScratchAllocationFailure,
}

/// Irreversible process-heap publication of one Fragment root cohort.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessRegionFragmentInstallCommit {
    /// Imported graph and binary virtual-heap accounting.
    pub report: RegionSetFragmentInstallReport,
    /// A contained owner panicked while retiring after publication.
    pub retirement_incident: bool,
}

/// Prepared sole-owner transaction for one complete process root inventory.
#[doc(hidden)]
pub struct ProcessRegionFragmentInstaller<'heap, 'roots> {
    heap: ProcessTermScope<'heap>,
    lease: &'heap SchedulerTermLease,
    roots: Rootset<'roots>,
    root_words: Box<[ExecutionWord]>,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Irreversible publication of one ordered activated-module value cohort.
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessRegionModuleLiteralBatchInstallCommit {
    built_results: ProcessBuiltTermCohort,
    /// Exact imported graph and binary virtual-heap observation.
    pub report: RegionSetFragmentInstallReport,
    /// A contained old or source owner panicked while retiring after commit.
    pub retirement_incident: bool,
}

impl ProcessRegionModuleLiteralBatchInstallCommit {
    /// Consume the commit into its opaque ordered values and observations.
    pub fn into_parts(self) -> (ProcessBuiltTermCohort, RegionSetFragmentInstallReport, bool) {
        (self.built_results, self.report, self.retirement_incident)
    }
}

/// Irreversible process-heap publication of one owned-value cohort.
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessRegionOwnedTermCohortInstallCommit {
    /// Imported graph and binary virtual-heap accounting.
    pub report: RegionSetFragmentInstallReport,
    /// Imported words that arrived as an attached message fragment.
    pub fragment_words: usize,
    /// Exact allocation custody for an incoming message fragment.
    pub fragment_span: Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
    /// Source-qualified permission to finish publication after area retirement begins.
    pub literal_area_admissions: Vec<dreamvm_term::ResidentLiteralAreaAdmission>,
    /// A contained owner panicked while retiring after publication.
    pub retirement_incident: bool,
}

impl ProcessRegionOwnedTermInstaller<'_, '_> {
    /// Consume the prepared source and fill one unpublished resident slot.
    ///
    /// # Errors
    ///
    /// Returns the exact prepublication Fragment install failure. Existing
    /// roots, the output slot, and every heap-policy word remain unchanged.
    pub fn install(
        self,
        exported_slot: &mut ExecutionWord,
    ) -> Result<ProcessRegionFragmentInstallCommit, RegionSetFragmentInstallFailure> {
        let Self {
            mut inner,
            prepared,
        } = self;
        let base = inner.heap.policy.region_set_binary_vheap_base();
        let commit = inner
            .heap
            .region
            .owner_mut()
            .install_prepared_same_vm_owned_term(inner.lease, inner.root_words, prepared, base)?;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            inner
                .roots
                .publish_rewritten(inner.heap.region.owner(), inner.lease, rewritten);
        }
        inner
            .heap
            .policy
            .settle_region_set_install_report(&commit.report);
        *exported_slot = commit.exported_root;
        Ok(ProcessRegionFragmentInstallCommit {
            report: commit.report,
            retirement_incident: commit.retirement_incident,
        })
    }
}

impl ProcessRegionModuleLiteralBatchInstaller<'_, '_> {
    /// Commit all activated values and return their opaque ordered cohort.
    ///
    /// The RegionSet swap is the sole irreversible point. After it succeeds,
    /// existing-root rewrites, all five binary-vheap policy assignments, and
    /// cohort construction are allocation-free and infallible.
    ///
    /// # Errors
    ///
    /// Returns the exact prepublication Fragment install failure. Existing
    /// roots and every heap-policy word remain unchanged.
    pub fn install(
        self,
    ) -> Result<ProcessRegionModuleLiteralBatchInstallCommit, RegionSetFragmentInstallFailure> {
        let Self {
            mut inner,
            prepared,
        } = self;
        let literal_area_admission_cell = inner
            .heap
            .prepare_shared_literal_area_admissions(prepared.may_admit_literal_area_admissions())?;
        let base = inner.heap.policy.region_set_binary_vheap_base();
        let commit = inner
            .heap
            .region
            .owner_mut()
            .install_prepared_same_vm_module_literal_batch(
                inner.lease,
                inner.root_words,
                prepared,
                base,
            )?;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            inner
                .roots
                .publish_rewritten(inner.heap.region.owner(), inner.lease, rewritten);
        }
        inner
            .heap
            .policy
            .settle_region_set_install_report(&commit.report);
        Ok(ProcessRegionModuleLiteralBatchInstallCommit {
            built_results: ProcessBuiltTermCohort {
                words: dreamvm_term::RegionSetTermBuildOutputs::from_vec(
                    commit.exported_roots.into_vec(),
                ),
                literal_area_admissions: commit_shared_literal_area_admissions(
                    literal_area_admission_cell,
                    commit.literal_area_admissions,
                ),
                _thread_bound: core::marker::PhantomData,
            },
            report: commit.report,
            retirement_incident: commit.retirement_incident,
        })
    }
}

impl ProcessRegionOwnedTermCohortInstaller<'_, '_, '_> {
    /// Commit every owned field and fill the prepared unpublished slots.
    ///
    /// # Errors
    ///
    /// Returns the exact prepublication Fragment install failure. Existing
    /// roots, output slots, and every heap-policy word remain unchanged.
    pub fn install(
        self,
    ) -> Result<ProcessRegionOwnedTermCohortInstallCommit, RegionSetFragmentInstallFailure> {
        let Self {
            mut inner,
            prepared,
            output_slots,
        } = self;
        let base = inner.heap.policy.region_set_binary_vheap_base();
        let commit = inner
            .heap
            .region
            .owner_mut()
            .install_prepared_same_vm_owned_term_cohort(
                inner.lease,
                inner.root_words,
                prepared,
                base,
            )?;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            inner
                .roots
                .publish_rewritten(inner.heap.region.owner(), inner.lease, rewritten);
        }
        inner
            .heap
            .policy
            .settle_region_set_install_report(&commit.report);
        debug_assert_eq!(output_slots.len(), commit.exported_roots.len());
        output_slots.copy_from_slice(&commit.exported_roots);
        Ok(ProcessRegionOwnedTermCohortInstallCommit {
            report: commit.report,
            fragment_words: 0,
            fragment_span: commit.fragment_span,
            retirement_incident: commit.retirement_incident,
            literal_area_admissions: commit.literal_area_admissions,
        })
    }
}

impl ProcessRegionOwnedTermImportBatchInstaller<'_, '_, '_> {
    /// Apply the original receiver fit to this exact prepared mailbox copy.
    #[doc(hidden)]
    #[must_use]
    pub fn with_incoming_message_allocation(
        mut self,
        allocation: Option<dreamvm_term::RegionSetIncomingMessageAllocation>,
    ) -> Self {
        self.prepared = self.prepared.with_incoming_message_allocation(allocation);
        self
    }

    /// Commit all imported sources and fill the unpublished output cohort.
    ///
    /// # Errors
    ///
    /// Returns the exact prepublication Fragment install failure. Existing
    /// roots, output slots, and every heap-policy word remain unchanged.
    pub fn install_import_batch(
        self,
    ) -> Result<ProcessRegionOwnedTermCohortInstallCommit, RegionSetFragmentInstallFailure> {
        self.install_import_batch_with_fragment_slot(|| Ok(()))
    }

    /// Reserve attached-fragment custody after planning and before heap commit.
    ///
    /// The callback runs only for a nonempty Fragment placement. Refusal leaves
    /// the original heap, complete roots and output slots unchanged.
    ///
    /// # Errors
    /// Returns source, allocation, reservation or destination refusal.
    #[doc(hidden)]
    pub fn install_import_batch_with_fragment_slot(
        self,
        reserve_fragment_slot: impl FnMut() -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<ProcessRegionOwnedTermCohortInstallCommit, RegionSetFragmentInstallFailure> {
        self.install_import_batch_with_fragment_slot_and_ref_events(reserve_fragment_slot, None)
    }

    /// Observe incoming payload references before the same atomic heap commit.
    ///
    /// A provisional caller scan may observe fitting and fallback attempts;
    /// its mailbox effect must wait for successful publication. With `None`,
    /// the existing import does no reference-probe traversal.
    ///
    /// # Errors
    /// Returns original source, reservation or destination refusal.
    #[doc(hidden)]
    pub fn install_import_batch_with_fragment_slot_and_ref_events(
        self,
        reserve_fragment_slot: impl FnMut() -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
        ref_events: Option<&mut dyn FnMut([u32; 3])>,
    ) -> Result<ProcessRegionOwnedTermCohortInstallCommit, RegionSetFragmentInstallFailure> {
        let Self {
            mut inner,
            prepared,
            output_slots,
        } = self;
        let base = inner.heap.policy.region_set_binary_vheap_base();
        let flat_merge = inner.roots.take_flat_merge_refresh();
        let commit = inner
            .heap
            .region
            .owner_mut()
            .install_prepared_same_vm_owned_term_import_batch_with_fragment_slot_and_ref_events(
                inner.lease,
                inner.root_words,
                prepared,
                base,
                reserve_fragment_slot,
                ref_events,
                flat_merge,
            )?;
        let fragment_words = if commit.report.placed_in_fragment {
            commit.report.imported_allocation_words
        } else {
            0
        };
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            inner
                .roots
                .publish_rewritten(inner.heap.region.owner(), inner.lease, rewritten);
        }
        inner
            .heap
            .policy
            .settle_region_set_install_report(&commit.report);
        debug_assert_eq!(output_slots.len(), commit.exported_roots.len());
        output_slots.copy_from_slice(&commit.exported_roots);
        Ok(ProcessRegionOwnedTermCohortInstallCommit {
            report: commit.report,
            fragment_words,
            fragment_span: commit.fragment_span,
            retirement_incident: commit.retirement_incident,
            literal_area_admissions: commit.literal_area_admissions,
        })
    }
}

impl ProcessRegionFragmentInstaller<'_, '_> {
    /// Install one whole heap-only mailbox payload and optional live label.
    ///
    /// The caller supplies unpublished holder slots whose shape was reserved
    /// from this exact cohort before root-inventory preparation. After the
    /// RegionSet commit, every holder, root, and policy assignment is
    /// infallible.
    ///
    /// # Errors
    ///
    /// Returns the exact prepublication Fragment install failure. Existing
    /// roots, output slots, and every heap-policy word remain unchanged.
    ///
    /// # Panics
    ///
    /// Panics if the supplied live-label slot shape differs from the prepared
    /// cohort, which violates the caller's reservation invariant.
    pub fn install_prepared_mailbox_cohort(
        mut self,
        cohort: RegionSetDetachedMailboxCohort,
        payload_slot: &mut ExecutionWord,
        mut live_label_slot: Option<&mut ExecutionWord>,
    ) -> Result<ProcessRegionFragmentInstallCommit, RegionSetFragmentInstallFailure> {
        assert_eq!(
            cohort.has_live_label(),
            live_label_slot.is_some(),
            "a prepared mailbox publication reserves the exact typed role slots"
        );
        let base = self.heap.policy.region_set_binary_vheap_base();
        let occupied = self
            .heap
            .region
            .heap_word_observation()
            .contiguous_young_words();
        let allocation = dreamvm_term::RegionSetIncomingMessageAllocation::new(
            self.heap
                .policy
                .max_heap_limits
                .young
                .saturating_sub(occupied)
                .saturating_sub(crate::MESSAGE_HEAP_REDZONE_WORDS),
        );
        let commit = self
            .heap
            .region
            .owner_mut()
            .install_detached_mailbox_cohort(
                self.lease,
                self.root_words,
                cohort,
                allocation,
                base,
            )?;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            self.roots
                .publish_rewritten(self.heap.region.owner(), self.lease, rewritten);
        }
        self.heap
            .policy
            .settle_region_set_install_report(&commit.report);
        *payload_slot = commit.payload_root;
        if let Some(slot) = live_label_slot.as_mut() {
            **slot = commit
                .live_label_root
                .expect("the prepared live-label role has one destination root");
        }
        Ok(ProcessRegionFragmentInstallCommit {
            report: commit.report,
            retirement_incident: commit.retirement_incident,
        })
    }

    /// Install one move-only detached value into one unpublished holder slot.
    ///
    /// Inline values mint directly in the already validated owner. A selected
    /// Fragment installs only its reachable graph. Fitting tuple and cons
    /// graphs preserve the backing; other imports replace it atomically.
    /// Rejection preserves the complete existing root inventory and all five
    /// binary-vheap policy words.
    ///
    /// # Errors
    ///
    /// Returns the exact detached-value or Fragment install failure before a
    /// rejected state is published.
    pub fn install_prepared_detached_term(
        mut self,
        detached: DetachedTerm,
        exported_slot: &mut ExecutionWord,
    ) -> Result<ProcessRegionFragmentInstallCommit, RegionSetFragmentInstallFailure> {
        let base = self.heap.policy.region_set_binary_vheap_base();
        let commit = self.heap.region.owner_mut().install_detached_term(
            self.lease,
            self.root_words,
            detached,
            base,
        )?;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            self.roots
                .publish_rewritten(self.heap.region.owner(), self.lease, rewritten);
        }
        self.heap
            .policy
            .settle_region_set_install_report(&commit.report);
        *exported_slot = commit.exported_root;
        Ok(ProcessRegionFragmentInstallCommit {
            report: commit.report,
            retirement_incident: commit.retirement_incident,
        })
    }

    /// Install one detached value and return its opaque unpublished result.
    ///
    /// This purpose-specific trap-resume terminal keeps the installed execution
    /// word below the process heap boundary. The scheduler may consume the
    /// returned [`ProcessBuiltTerm`] only through its private result partition.
    ///
    /// # Errors
    ///
    /// Returns a detached-source or destination-install rejection before publication.
    pub fn install_prepared_detached_term_built(
        mut self,
        detached: DetachedTerm,
    ) -> Result<
        (ProcessBuiltTerm, ProcessRegionFragmentInstallCommit),
        RegionSetFragmentInstallFailure,
    > {
        let base = self.heap.policy.region_set_binary_vheap_base();
        let commit = self.heap.region.owner_mut().install_detached_term(
            self.lease,
            self.root_words,
            detached,
            base,
        )?;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            self.roots
                .publish_rewritten(self.heap.region.owner(), self.lease, rewritten);
        }
        self.heap
            .policy
            .settle_region_set_install_report(&commit.report);
        Ok((
            ProcessBuiltTerm {
                fragment_words: 0,
                fragment_span: None,
                cohort_outputs: None,
                literal_area_admissions: None,
                word: commit.exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            ProcessRegionFragmentInstallCommit {
                report: commit.report,
                retirement_incident: commit.retirement_incident,
            },
        ))
    }

    /// Consume one unique Fragment and atomically install all declared roots.
    ///
    /// `exported_slots` must be the already reserved, unpublished holder
    /// cohort. Its length is checked by the RegionSet planner before owner
    /// publication. After that publication every assignment here is
    /// infallible: the complete old inventory is rewritten, both binary
    /// virtual-heap totals are replaced, and every exported slot is filled.
    ///
    /// # Errors
    ///
    /// Returns the exact prepublication RegionSet failure. Existing roots,
    /// exported slots, and every heap-policy word remain unchanged.
    ///
    /// # Panics
    ///
    /// Panics only if a successful RegionSet plan returns a different export
    /// arity than it validated before publication.
    pub fn install_prepared_fragment(
        mut self,
        fragment: SealedUniqueFragment,
        exported_slots: &mut [ExecutionWord],
    ) -> Result<ProcessRegionFragmentInstallCommit, RegionSetFragmentInstallFailure> {
        let base = self.heap.policy.region_set_binary_vheap_base();
        let commit = self.heap.region.owner_mut().install_fragment_root_batch(
            self.lease,
            self.root_words,
            fragment,
            exported_slots.len(),
            base,
        )?;
        assert_eq!(
            commit.exported_roots.len(),
            exported_slots.len(),
            "the RegionSet planner validates the reserved export arity before publication"
        );
        self.roots.publish_rewritten(
            self.heap.region.owner(),
            self.lease,
            &commit.rewritten_existing_roots,
        );
        self.heap
            .policy
            .settle_region_set_install_report(&commit.report);
        exported_slots.copy_from_slice(&commit.exported_roots);
        Ok(ProcessRegionFragmentInstallCommit {
            report: commit.report,
            retirement_incident: commit.retirement_incident,
        })
    }
}
