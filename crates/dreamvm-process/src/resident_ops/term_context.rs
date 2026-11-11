//! `ProcessTermContext` term operations.

use super::*;

impl<'scope> ProcessTermContext<'scope> {
    fn borrow(&self) -> ProcessTermScopeBorrow<'_, 'scope> {
        let scope = self
            .heap
            .take()
            .expect("process term scope is not already borrowed");
        ProcessTermScopeBorrow {
            context: self,
            scope: Some(scope),
        }
    }

    fn borrow_mut(&self) -> ProcessTermScopeBorrow<'_, 'scope> {
        self.borrow()
    }

    /// Observe the actual current heap's encode read claim before a producer
    /// withdraws any original construction owner.
    #[doc(hidden)]
    pub fn is_encode_fenced(&self) -> bool {
        self.borrow().is_encode_fenced()
    }

    /// Lend the one current heap scope to a synchronous native operation.
    ///
    /// The checked scope loan closes before the operation can return a term view
    /// or let its owner perform slot accounting, collection, or settlement.
    #[doc(hidden)]
    pub fn with_current_scope<R>(
        &self,
        run: impl for<'short> FnOnce(&'short mut dreamvm_gc::ProcessTermScope<'scope>) -> R,
    ) -> R {
        let mut scope = self.borrow_mut();
        run(&mut scope)
    }

    /// Attempt the original binary-match transaction inside this heap loan.
    /// Capacity misses retain their plan and require the ordinary stopped path.
    /// # Errors
    /// Returns the original source, callback or tail-install refusal.
    /// # Panics
    /// Panics if the backend does not invoke preparation exactly once.
    #[doc(hidden)]
    #[allow(clippy::type_complexity)]
    pub fn try_binary_match_source_tail_build<E>(
        &self,
        lease: &SchedulerTermLease,
        word: ExecutionWord,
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
        Result<Option<dreamvm_gc::ProcessRegionTermTailBuildAttempt>, E>,
        dreamvm_term::RegionSetTermBuildRejection,
    > {
        self.borrow_mut()
            .try_binary_match_source_tail_build(lease, word, prepare)
    }

    /// Append one cons through this exact current heap lender, if it fits.
    /// A miss publishes nothing and the caller keeps its original inputs.
    ///
    /// # Errors
    /// Rejects the interpreter-private non-value sentinel as an element.
    #[doc(hidden)]
    pub fn try_put_list(
        &self,
        head: ExecutionWord,
        tail: ExecutionWord,
    ) -> Result<Option<ExecutionWord>, dreamvm_term::RegionSetTermBuildRejection> {
        self.borrow_mut().try_put_list(head, tail)
    }

    /// Append one tuple through this exact current heap lender, if it fits.
    ///
    /// # Errors
    /// Rejects the interpreter-private non-value sentinel as an element.
    #[doc(hidden)]
    pub fn try_put_tuple(
        &self,
        fields: &[ExecutionWord],
    ) -> Result<Option<ExecutionWord>, dreamvm_term::RegionSetTermBuildRejection> {
        self.borrow_mut().try_put_tuple(fields)
    }

    /// Append one finite float through this exact current heap lender, if it fits.
    ///
    /// # Errors
    /// Rejects encode-fenced heaps or non-finite floats before mutation.
    #[doc(hidden)]
    pub fn try_put_float(
        &self,
        value: f64,
    ) -> Result<Option<ExecutionWord>, dreamvm_term::RegionSetTermBuildRejection> {
        self.borrow_mut().try_put_float(value)
    }

    /// Append one single-pair FlatMap update through this exact current heap
    /// lender, if it is decided by immediate keys and fits in the young tail.
    #[doc(hidden)]
    pub fn try_put_flat_map_update(
        &self,
        exact: bool,
        source: ExecutionWord,
        key: ExecutionWord,
        value: ExecutionWord,
    ) -> Option<dreamvm_term::RegionSetInlineFlatMapUpdate> {
        self.borrow_mut()
            .try_put_flat_map_update(exact, source, key, value)
    }

    /// Append a reversed proper list (`<= max_cells`) onto `tail` in vacant
    /// young capacity.
    #[doc(hidden)]
    pub fn try_reverse_proper_list_onto_tail(
        &self,
        list: ExecutionWord,
        tail: ExecutionWord,
        max_cells: usize,
    ) -> Result<Option<ExecutionWord>, dreamvm_term::RegionSetTermBuildRejection> {
        self.borrow_mut()
            .try_reverse_proper_list_onto_tail(list, tail, max_cells)
    }

    /// Append the UTF-8 codepoint list of `atom` in vacant young capacity.
    #[doc(hidden)]
    pub fn try_atom_to_list(
        &self,
        atom: ExecutionWord,
    ) -> Result<Option<ExecutionWord>, dreamvm_term::RegionSetTermBuildRejection> {
        self.borrow_mut().try_atom_to_list(atom)
    }

    /// Append a replaced-element tuple (`arity <= 16`) in vacant young capacity.
    #[doc(hidden)]
    pub fn try_setelement(
        &self,
        index_one_based: i64,
        tuple: ExecutionWord,
        value: ExecutionWord,
    ) -> Result<Option<ExecutionWord>, dreamvm_term::RegionSetTermBuildRejection> {
        self.borrow_mut()
            .try_setelement(index_one_based, tuple, value)
    }

    /// Append a byte-aligned `binary:part` slice in vacant young capacity.
    #[doc(hidden)]
    pub fn try_binary_part(
        &self,
        subject: ExecutionWord,
        byte_start: usize,
        byte_len: usize,
    ) -> Result<Option<ExecutionWord>, dreamvm_term::RegionSetTermBuildRejection> {
        self.borrow_mut()
            .try_binary_part(subject, byte_start, byte_len)
    }

    /// Append an ETS candidate bucket into vacant young capacity via `build`.
    #[doc(hidden)]
    pub fn try_put_ets_bucket_with<E>(
        &self,
        build: impl FnOnce(
            &mut dreamvm_term::RegionSetSegment<'_>,
        ) -> Result<Option<(ExecutionWord, usize, usize)>, E>,
    ) -> Result<Option<ExecutionWord>, E> {
        self.borrow_mut().try_put_ets_bucket_with(build)
    }

    /// Check whether a rootless PID leaf fits in vacant cold capacity.
    #[doc(hidden)]
    #[must_use]
    pub fn has_vacant_rootless_pid_capacity(&self, lease: &SchedulerTermLease) -> bool {
        self.borrow().has_vacant_rootless_pid_capacity(lease)
    }

    /// Check whether `direct_words` of bounded cons cells fit in vacant young capacity.
    #[doc(hidden)]
    #[must_use]
    pub fn has_vacant_bounded_cons_capacity(
        &self,
        lease: &SchedulerTermLease,
        direct_words: usize,
    ) -> bool {
        self.borrow()
            .has_vacant_bounded_cons_capacity(lease, direct_words)
    }

    /// Attempt a fitting rootless PID build inline inside the active slot.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains typed failure details"
    )]
    pub fn try_stateless_rootless_pid_build(
        &self,
        lease: &SchedulerTermLease,
        plan: dreamvm_term::PreparedTermBuildPlan,
        atoms: &dreamvm_atom_table::AtomTable,
    ) -> Result<
        dreamvm_gc::ProcessRegionRootlessPidBuildAttempt,
        dreamvm_gc::ProcessRegionRootlessPidBuildFailure<
            core::convert::Infallible,
            dreamvm_atom_table::AtomTableError,
        >,
    > {
        let mut scope = self.borrow_mut();
        let attempt = scope.try_rootless_pid_build(lease, plan, |atom: erly_symbols::Atom| {
            atoms.intern(atom.as_str())
        })?;
        if matches!(
            &attempt,
            dreamvm_gc::ProcessRegionRootlessPidBuildAttempt::Appended(_)
        ) {
            let (_, occupied) = scope.young_allocation_pressure_base();
            dreamvm_term::refresh_young_alloc_occupancy(occupied);
        }
        Ok(attempt)
    }

    /// Attempt a fitting bounded cons build inline inside the active slot.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains typed failure details"
    )]
    pub fn try_stateless_bounded_cons_build(
        &self,
        lease: &SchedulerTermLease,
        plan: dreamvm_term::PreparedTermBuildPlan,
        pins: Vec<dreamvm_term::RegionSetPinnedTerm>,
        atoms: &dreamvm_atom_table::AtomTable,
    ) -> Result<
        dreamvm_gc::ProcessRegionConsBuildAttempt,
        dreamvm_gc::ProcessRegionConsBuildFailure<dreamvm_atom_table::AtomTableError>,
    > {
        let mut scope = self.borrow_mut();
        let attempt =
            scope.try_bounded_cons_build(lease, plan, pins, |atom: erly_symbols::Atom| {
                atoms.intern(atom.as_str())
            })?;
        if matches!(
            &attempt,
            dreamvm_gc::ProcessRegionConsBuildAttempt::Appended(_)
        ) {
            let (_, occupied) = scope.young_allocation_pressure_base();
            dreamvm_term::refresh_young_alloc_occupancy(occupied);
        }
        Ok(attempt)
    }

    /// Attempt the canonical nonmoving stateless result transaction through this
    /// exact lender. A miss retains its original prepared plan and local roots.
    ///
    /// # Errors
    /// Returns original qualification or construction refusal before mutation.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the original canonical plan or prepared receipt"
    )]
    pub fn try_stateless_term_tail_build(
        &self,
        lease: &SchedulerTermLease,
        plan: dreamvm_term::PreparedTermBuildPlan,
        pins: Vec<dreamvm_term::RegionSetPinnedTerm>,
        atoms: &dreamvm_atom_table::AtomTable,
    ) -> Result<
        dreamvm_gc::ProcessRegionTermTailBuildAttempt,
        dreamvm_gc::ProcessRegionTermTailBuildFailure<dreamvm_atom_table::AtomTableError>,
    > {
        let mut scope = self.borrow_mut();
        let attempt =
            scope.try_term_tail_build(lease, plan, pins, |atom: erly_symbols::Atom| {
                atoms.intern(atom.as_str())
            })?;
        if matches!(
            &attempt,
            dreamvm_gc::ProcessRegionTermTailBuildAttempt::Appended(_)
        ) {
            let (_, occupied) = scope.young_allocation_pressure_base();
            dreamvm_term::refresh_young_alloc_occupancy(occupied);
        }
        Ok(attempt)
    }

    /// Resolve one original resident map selection without moving its source.
    /// A miss or refusal returns that same selection to its owning transaction.
    /// # Errors
    /// Returns the canonical activation, pin or allocation refusal.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        clippy::result_large_err,
        reason = "the original selection remains owned on miss and refusal"
    )]
    pub fn try_install_resident_get_map_elements_selection(
        &self,
        lease: &SchedulerTermLease,
        selection: dreamvm_term::PreparedGetMapElementsSelectionBatch,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
    ) -> Result<
        Result<
            dreamvm_gc::ProcessBuiltTermCohort,
            dreamvm_term::PreparedGetMapElementsSelectionBatch,
        >,
        (
            dreamvm_term::PreparedGetMapElementsSelectionBatch,
            dreamvm_term::RegionSetPersistentMapPairFailure<core::convert::Infallible>,
        ),
    > {
        self.borrow_mut()
            .try_install_resident_get_map_elements_selection(lease, selection, capability)
    }

    /// Try one original map-update point under this lexical heap borrower.
    ///
    /// # Errors
    /// Returns the canonical refusal with original promotion custody.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        clippy::result_large_err,
        reason = "the original point and promotion remain owned on refusal"
    )]
    pub fn try_install_nonmoving_map_update_point(
        &self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        current_map: &mut ExecutionWord,
        key: ExecutionWord,
        value: ExecutionWord,
        hash: u64,
        route: dreamvm_term::PreparedMapUpdatePointRoute,
        promotion: Option<dreamvm_term::PreparedMapUpdateFlatPromotion>,
    ) -> Result<
        dreamvm_gc::ProcessRegionMapUpdatePointAttempt,
        dreamvm_gc::ProcessRegionMapUpdatePointFailure<core::convert::Infallible>,
    > {
        let mut scope = self.borrow_mut();
        let attempt = scope.try_install_nonmoving_map_update_point(
            lease,
            update_generation,
            current_map,
            key,
            value,
            hash,
            route,
            promotion,
        )?;
        if matches!(
            &attempt,
            dreamvm_gc::ProcessRegionMapUpdatePointAttempt::Committed(_)
        ) {
            let (_, occupied) = scope.young_allocation_pressure_base();
            dreamvm_term::refresh_young_alloc_occupancy(occupied);
        }
        Ok(attempt)
    }

    /// Install an all-inline module-literal batch without moving roots.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "ready, fallback, and retained refusal carry distinct ownership"
    )]
    pub fn try_install_inline_module_literal_batch(
        &self,
        lease: &SchedulerTermLease,
        prepared: dreamvm_term::PreparedModuleLiteralValueBatch,
    ) -> Result<
        Result<dreamvm_gc::ProcessBuiltTermCohort, dreamvm_term::PreparedModuleLiteralValueBatch>,
        (
            dreamvm_term::PreparedModuleLiteralValueBatch,
            dreamvm_term::RegionSetFragmentInstallFailure,
        ),
    > {
        self.borrow()
            .try_install_inline_module_literal_batch(lease, prepared)
    }

    /// Install a fitting direct module-literal batch without moving roots.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "ready, fallback, and retained refusal carry distinct ownership"
    )]
    pub fn try_install_direct_module_literal_batch(
        &self,
        lease: &SchedulerTermLease,
        prepared: dreamvm_term::PreparedModuleLiteralValueBatch,
        charge: impl FnMut(usize),
    ) -> Result<
        Result<dreamvm_gc::ProcessBuiltTermCohort, dreamvm_term::PreparedModuleLiteralValueBatch>,
        (
            dreamvm_term::PreparedModuleLiteralValueBatch,
            dreamvm_term::RegionSetFragmentInstallFailure,
        ),
    > {
        let mut scope = self.borrow_mut();
        let attempt = scope.try_install_direct_module_literal_batch(lease, prepared, charge)?;
        if attempt.is_ok() {
            let (_, occupied) = scope.young_allocation_pressure_base();
            dreamvm_term::refresh_young_alloc_occupancy(occupied);
        }
        Ok(attempt)
    }

    /// Project one resident map child into an exact holder-owned nil tail.
    #[doc(hidden)]
    pub fn fulfill_nonmoving_map_update_resident_semantic_root(
        &self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
        target: &mut ExecutionWord,
    ) -> Result<(), dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure<core::convert::Infallible>>
    {
        self.borrow()
            .fulfill_nonmoving_map_update_resident_semantic_root(
                lease,
                source,
                update_generation,
                source_role,
                need,
                target,
            )
    }

    /// Bind one exact process term scope for this run slice.
    #[must_use]
    pub fn new(scope: &'scope mut dreamvm_gc::ProcessTermScope<'_>) -> Self {
        Self {
            heap: Cell::new(Some(scope.reborrow())),
            _thread_bound: PhantomData,
        }
    }

    pub(super) fn nil(&self) -> ExecutionWord {
        self.borrow().nil()
    }

    /// The copy an earlier move of this activated literal left in this
    /// process, or `None` when it was never copied or no longer stands.
    ///
    /// A pure read for resident operand preparation: the word is written to
    /// a register or retained argument holder before any collection can run.
    /// `None` sends the caller to the installing materialization.
    #[doc(hidden)]
    #[must_use]
    pub fn reused_module_literal_word(
        &self,
        selection: &dreamvm_term::ActivatedModuleLiteralSelection<'_>,
    ) -> Option<ExecutionWord> {
        self.borrow().reused_module_literal_word(selection)
    }

    /// Construct one small integer under this exact process scope.
    ///
    /// # Errors
    ///
    /// Rejects a value outside the signed i60 immediate range.
    #[doc(hidden)]
    pub fn small_word(
        &self,
        value: i64,
    ) -> Result<ExecutionWord, dreamvm_term::ExecutionWordError> {
        self.borrow().small(value)
    }

    /// Construct one canonical atom under this exact process scope.
    ///
    /// # Errors
    ///
    /// Rejects an atom registry index that cannot fit the selected word.
    #[doc(hidden)]
    pub fn atom_word(
        &self,
        atom: &AtomIndex,
    ) -> Result<ExecutionWord, dreamvm_term::ExecutionWordError> {
        self.borrow().atom(atom)
    }

    /// Project one resident cons into caller-owned unpublished slots.
    ///
    /// The exact process owner classifies and copies both children before
    /// either caller slot changes. The operation performs no allocation and
    /// no child word escapes a heap-owner borrow.
    #[doc(hidden)]
    pub fn project_list_cell_into(
        &self,
        source_slot: &mut ExecutionWord,
        head_slot: &mut ExecutionWord,
    ) -> Result<
        dreamvm_term::RegionSetResidentListCell,
        dreamvm_term::RegionSetTermProjectionRejection,
    > {
        self.borrow_mut()
            .project_list_cell_into(source_slot, head_slot)
    }

    /// Validate the complete selected `hibernate/3` source without exposing a
    /// process word or owner capability.
    #[doc(hidden)]
    pub fn classify_hibernate3_arguments(
        &self,
        module: ExecutionWord,
        function: ExecutionWord,
        arguments: ExecutionWord,
        max_arity: usize,
    ) -> Result<ResidentHibernate3ArgumentShape, ResidentHibernate3ArgumentFailure> {
        let mut identity = None;
        self.with_term_ref_pair(module, function, &mut |module, function| {
            identity = Some(match (module.as_atom(), function.as_atom()) {
                (Ok(Some(module)), Ok(Some(function))) => Ok(Some((module, function))),
                (Ok(_), Ok(_)) => Ok(None),
                (Err(failure), _) | (_, Err(failure)) => Err(failure),
            });
        })
        .map_err(ResidentHibernate3ArgumentFailure::Source)?;
        let identity = identity
            .expect("the exact pair lender invokes its callback once")
            .map_err(ResidentHibernate3ArgumentFailure::Projection)?;
        let Some((module, function)) = identity else {
            return Ok(ResidentHibernate3ArgumentShape::Badarg);
        };

        let mut shape = None;
        self.with_term_ref(arguments, &mut |arguments| {
            shape = Some(resident_hibernate3_list_arity(arguments, 0, max_arity));
        })
        .map_err(ResidentHibernate3ArgumentFailure::Source)?;
        let shape = shape
            .expect("the exact term lender invokes its callback once")
            .map_err(ResidentHibernate3ArgumentFailure::Projection)?;
        Ok(match shape {
            ResidentHibernate3ListShape::Ready(arity) => ResidentHibernate3ArgumentShape::Ready {
                module,
                function,
                arity,
            },
            ResidentHibernate3ListShape::Badarg => ResidentHibernate3ArgumentShape::Badarg,
            ResidentHibernate3ListShape::SystemLimit => {
                ResidentHibernate3ArgumentShape::SystemLimit
            }
        })
    }

    /// Copy one already classified proper argument list into unpublished
    /// caller slots under the same exact process owner.
    #[doc(hidden)]
    pub fn project_hibernate3_arguments_into(
        &self,
        arguments: ExecutionWord,
        output: &mut [ExecutionWord],
    ) -> Result<(), ResidentHibernate3ArgumentFailure> {
        let mut cursor = arguments;
        for slot in output {
            match self
                .project_list_cell_into(&mut cursor, slot)
                .map_err(ResidentHibernate3ArgumentFailure::Projection)?
            {
                dreamvm_term::RegionSetResidentListCell::Cons => {}
                dreamvm_term::RegionSetResidentListCell::Nil
                | dreamvm_term::RegionSetResidentListCell::Improper => {
                    return Err(ResidentHibernate3ArgumentFailure::ShapeChanged);
                }
            }
        }
        let mut terminal_is_nil = false;
        self.with_term_ref(cursor, &mut |terminal| {
            terminal_is_nil = terminal.is_nil();
        })
        .map_err(ResidentHibernate3ArgumentFailure::Source)?;
        if !terminal_is_nil {
            return Err(ResidentHibernate3ArgumentFailure::ShapeChanged);
        }
        Ok(())
    }

    /// Copy one resident tuple child into a caller-owned unpublished slot.
    ///
    /// The exact process owner validates the tuple and child before the output
    /// changes. The operation performs no allocation and no child word escapes
    /// the process heap borrow.
    #[doc(hidden)]
    pub fn project_tuple_element_into(
        &self,
        tuple: ExecutionWord,
        index: usize,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, dreamvm_term::RegionSetTermProjectionRejection> {
        self.borrow_mut()
            .project_tuple_element_into(tuple, index, output_slot)
    }

    /// Copy one resident fun's complete captured environment into caller-owned
    /// unpublished roots.
    ///
    /// The exact process owner validates the source, extent, and every child
    /// before changing any output slot.
    #[doc(hidden)]
    pub fn project_fun_environment_into(
        &self,
        fun: ExecutionWord,
        output_slots: &mut [ExecutionWord],
    ) -> Result<bool, dreamvm_term::RegionSetTermProjectionRejection> {
        self.borrow_mut()
            .project_fun_environment_into(fun, output_slots)
    }

    /// Copy one selected resident fun environment child into a caller-owned
    /// unpublished slot.
    ///
    /// The exact process owner validates the fun and selected child before
    /// changing the output. Other environment children are not inspected. A
    /// non-fun returns `Ok(false)` with the output untouched.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for a stale or malformed fun, an
    /// invalid selected child, or an out-of-range environment index.
    #[doc(hidden)]
    pub fn project_fun_environment_element_into(
        &self,
        fun: ExecutionWord,
        index: usize,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, dreamvm_term::RegionSetFunEnvironmentProjectionRejection> {
        self.borrow_mut()
            .project_fun_environment_element_into(fun, index, output_slot)
    }

    /// Copy named native-record fields into caller-owned unpublished slots.
    ///
    /// Every field and child is validated before any output changes. The
    /// operation performs no allocation and no child word escapes the exact
    /// process heap borrow.
    #[doc(hidden)]
    pub fn project_native_record_fields_into(
        &self,
        record: ExecutionWord,
        fields: &[AtomIndex],
        output_slots: &mut [ExecutionWord],
    ) -> Result<bool, dreamvm_term::RegionSetTermProjectionRejection> {
        self.borrow_mut()
            .project_native_record_fields_into(record, fields, output_slots)
    }

    /// Classify and copy one native-record field into an unpublished slot.
    ///
    /// The exact identity, field presence, and child word are validated before
    /// the output changes. Failure returns only rootless canonical metadata.
    #[doc(hidden)]
    pub fn project_native_record_field_into(
        &self,
        record: ExecutionWord,
        identity: &dreamvm_term::RegionSetNativeRecordFieldIdentity,
        field: &AtomIndex,
        output_slot: &mut ExecutionWord,
    ) -> Result<
        dreamvm_term::RegionSetNativeRecordFieldProjection,
        dreamvm_term::RegionSetTermProjectionRejection,
    > {
        self.borrow_mut()
            .project_native_record_field_into(record, identity, field, output_slot)
    }

    /// Read cumulative semantic construction from this exact process heap.
    #[doc(hidden)]
    #[must_use]
    pub fn committed_allocation_words(&self) -> u64 {
        self.borrow().committed_allocation_words()
    }

    #[doc(hidden)]
    #[must_use]
    pub fn observation(&self) -> ProcessHeapObservation {
        ProcessHeapObservation::from_gc(self.borrow().observation())
    }

    /// O(1) check whether the young binary virtual heap has exceeded its threshold.
    #[doc(hidden)]
    #[must_use]
    #[inline]
    pub fn is_bin_vheap_full(&self) -> bool {
        self.borrow().is_bin_vheap_full()
    }

    pub(super) fn set_max_minor_gcs(&self, value: u16) {
        self.borrow_mut().set_max_minor_gcs(value);
    }

    pub(super) fn set_min_bin_vheap_size(&self, value: usize) -> usize {
        self.borrow_mut().set_min_bin_vheap_size(value)
    }

    pub(super) fn with_atom_word(&self, atom: &AtomIndex, install: &mut dyn FnMut(ExecutionWord)) {
        let word = self
            .borrow()
            .atom(atom)
            .expect("an AtomIndex always fits the execution-word atom payload");
        install(word);
    }

    /// Lend one execution word through a non-escaping resident term view.
    ///
    /// # Errors
    ///
    /// Returns a rejection if the word cannot be projected by this resident owner.
    pub fn with_term_ref(
        &self,
        word: ExecutionWord,
        read: &mut dyn for<'term> FnMut(RegionSetTermRef<'term>),
    ) -> Result<(), RegionSetTermRefRejection> {
        self.borrow_mut().with_term_ref(word, read)
    }

    /// Project the existing scalar lexical class decision without exposing a
    /// general resident term view.
    #[doc(hidden)]
    #[inline]
    pub fn owner_lexical_class(
        &self,
        word: ExecutionWord,
    ) -> Result<
        Result<dreamvm_term::LexicalTermClass, dreamvm_term::RegionSetTermProjectionRejection>,
        RegionSetTermRefRejection,
    > {
        // The joined context already owns the process scope. These canonical
        // immediate bits need no backing loan; compound and atom qualification
        // still belongs to the original heap consumer below.
        match dreamvm_term::execution_word_proof().classify_public(word) {
            Ok(dreamvm_term::DecodedExecutionWord::Small(_)) => {
                return Ok(Ok(dreamvm_term::LexicalTermClass::Integer));
            }
            Ok(dreamvm_term::DecodedExecutionWord::Nil) => {
                return Ok(Ok(dreamvm_term::LexicalTermClass::Nil));
            }
            _ => {}
        }
        self.borrow_mut().owner_lexical_class(word)
    }

    /// Project the existing Small ordering guard result for one resident word.
    #[doc(hidden)]
    #[inline]
    pub fn owner_lexical_small(
        &self,
        word: ExecutionWord,
    ) -> Result<Option<i64>, RegionSetTermRefRejection> {
        match dreamvm_term::execution_word_proof().classify_public(word) {
            Ok(dreamvm_term::DecodedExecutionWord::Small(value)) => return Ok(Some(value)),
            Ok(
                dreamvm_term::DecodedExecutionWord::Atom(_)
                | dreamvm_term::DecodedExecutionWord::Nil,
            ) => {
                return Ok(None);
            }
            _ => {}
        }
        self.borrow_mut().owner_lexical_small(word)
    }

    /// Project the 3-word identity of an internal ordinary reference for this resident word,
    /// or None if the word is not an internal ordinary reference or cannot be projected.
    #[doc(hidden)]
    #[inline]
    pub fn owner_lexical_internal_ref_words(&self, word: ExecutionWord) -> Option<[u32; 3]> {
        if matches!(
            dreamvm_term::execution_word_proof().classify_public(word),
            Ok(dreamvm_term::DecodedExecutionWord::Small(_)
                | dreamvm_term::DecodedExecutionWord::Atom(_)
                | dreamvm_term::DecodedExecutionWord::Nil
                | dreamvm_term::DecodedExecutionWord::NonValue)
        ) {
            return None;
        }
        let mut words = None;
        let _ = self.with_term_ref(word, &mut |term| {
            words = term.internal_ref_words();
        });
        words
    }

    /// Complete the existing resident exact-equality scalar probe.
    #[doc(hidden)]
    #[inline]
    pub fn owner_lexical_exact_probe(
        &self,
        word: ExecutionWord,
    ) -> Result<
        Result<dreamvm_term::RegionSetExactProbe, dreamvm_term::RegionSetTermProjectionRejection>,
        RegionSetTermRefRejection,
    > {
        let immediate = match dreamvm_term::execution_word_proof().classify_public(word) {
            Ok(dreamvm_term::DecodedExecutionWord::Small(value)) => {
                Some(dreamvm_term::RegionSetExactImmediate::Small(value))
            }
            Ok(dreamvm_term::DecodedExecutionWord::Nil) => {
                Some(dreamvm_term::RegionSetExactImmediate::Nil)
            }
            _ => None,
        };
        if let Some(immediate) = immediate {
            return Ok(Ok(dreamvm_term::RegionSetExactProbe::Immediate(immediate)));
        }
        self.borrow_mut().owner_lexical_exact_probe(word)
    }

    /// Return the watched-ref ordinal and fixed OTP reply or DOWN
    /// classification with the exact owned matched message. Both are fixed
    /// while the inbox root is installed and retained through detach retries.
    #[doc(hidden)]
    pub fn take_native_mailbox_matching_owned_with_kind(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        refs: &[DreamRef],
        budget: usize,
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> ResidentNativeMailboxTakeOutcome<Option<ResidentNativeOwnedMatch>> {
        take_native_mailbox_message_owned_from(
            process,
            self,
            lease,
            NativeMailboxTakeMode::Refs { refs },
            budget,
            retirement,
        )
        .map(|matched| {
            matched.map(|taken| {
                let NativeMailboxTaken::Message(message, token, selected, _) = taken else {
                    unreachable!("ref selection does not request system metadata");
                };
                let (watched_index, kind) =
                    selected.expect("one ref-selected message retains its matched ordinal");
                (message, watched_index, kind, token)
            })
        })
    }

    /// Select only alias-tagged request replies and their exact monitor DOWNs.
    /// A bare-reference reply is left in the mailbox for ordinary receive.
    #[doc(hidden)]
    pub fn take_native_request_matching_owned_with_kind(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        refs: &[DreamRef],
        budget: usize,
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> ResidentNativeMailboxTakeOutcome<Option<ResidentNativeOwnedMatch>> {
        take_native_mailbox_message_owned_from(
            process,
            self,
            lease,
            NativeMailboxTakeMode::AliasRequest(refs),
            budget,
            retirement,
        )
        .map(|matched| {
            matched.map(|taken| {
                let NativeMailboxTaken::Message(message, token, selected, _) = taken else {
                    unreachable!("request selection does not request system metadata");
                };
                let (watched_index, kind) =
                    selected.expect("one request-selected message retains its watched ref");
                (message, watched_index, kind, token)
            })
        })
    }

    /// Select correlated request messages only from the frozen ordinary prefix.
    /// Unmatched and malformed envelopes stay installed for ordinary receive.
    #[doc(hidden)]
    pub fn take_native_request_cleanup_matching_owned_with_kind(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        refs: &[DreamRef],
        budget: usize,
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> ResidentNativeMailboxTakeOutcome<Option<ResidentNativeOwnedMatch>> {
        take_native_mailbox_message_owned_from(
            process,
            self,
            lease,
            NativeMailboxTakeMode::AliasRequestCleanup(refs),
            budget,
            retirement,
        )
        .map(|matched| {
            matched.map(|taken| {
                let NativeMailboxTaken::Message(message, token, selected, _) = taken else {
                    unreachable!("request cleanup does not request system metadata");
                };
                let (watched_index, kind) =
                    selected.expect("one cleanup match retains its watched ref");
                (message, watched_index, kind, token)
            })
        })
    }

    /// Lend two execution words through one non-escaping owner borrow.
    ///
    /// # Errors
    ///
    /// Returns a rejection if either word cannot be projected by this resident owner.
    pub fn with_term_ref_pair(
        &self,
        left: ExecutionWord,
        right: ExecutionWord,
        read: &mut dyn for<'term> FnMut(RegionSetTermRef<'term>, RegionSetTermRef<'term>),
    ) -> Result<(), RegionSetTermRefRejection> {
        self.borrow_mut().with_term_ref_pair(left, right, read)
    }

    /// Run one bounded operand-local semantic read against this exact heap.
    #[doc(hidden)]
    pub fn start_or_resume_lexical_semantic_pair(
        &self,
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
        self.borrow_mut().start_or_resume_lexical_semantic_pair(
            workspace,
            capability,
            purpose,
            left,
            right,
            work_budget,
        )
    }

    /// Run one bounded exact hash against this exact heap.
    #[doc(hidden)]
    pub fn start_or_resume_lexical_semantic_hash(
        &self,
        workspace: &mut dreamvm_term::PreparedLexicalSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        operand: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedLexicalSemanticWorkspaceProgress,
        dreamvm_term::PreparedLexicalSemanticWorkspaceFailure,
    > {
        self.borrow_mut().start_or_resume_lexical_semantic_hash(
            workspace,
            capability,
            operand,
            work_budget,
        )
    }

    /// Classify one current resident map source.
    #[doc(hidden)]
    pub fn map_update_source_kind(
        &self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateSourceKind,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.borrow_mut().map_update_source_kind(lease, source)
    }

    /// Prepare one source-free direct HAMT candidate route.
    #[doc(hidden)]
    pub fn prepare_direct_hamt_point_candidates(
        &self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
    ) -> Result<
        dreamvm_term::PreparedDirectHamtPointCandidates,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.borrow_mut().prepare_direct_hamt_point_candidates(
            lease,
            source,
            update_generation,
            source_role,
            hash,
        )
    }

    /// Revalidate a direct HAMT route and return one public candidate key.
    #[doc(hidden)]
    pub fn direct_hamt_point_candidate_key(
        &self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        receipt: &dreamvm_term::PreparedDirectHamtPointCandidates,
        candidate: usize,
    ) -> Result<ExecutionWord, dreamvm_term::PreparedMapUpdateSemanticPlanRejection> {
        self.borrow_mut().direct_hamt_point_candidate_key(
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
        &self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
    ) -> Result<usize, dreamvm_term::PreparedMapUpdateSemanticPlanRejection> {
        self.borrow_mut().map_update_flat_pair_count(lease, source)
    }

    /// Prepare one Flat point-order candidate root.
    #[doc(hidden)]
    pub fn prepare_map_update_flat_key_root_need(
        &self,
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
        self.borrow_mut().prepare_map_update_flat_key_root_need(
            lease,
            update_generation,
            source_role,
            source,
            pair,
            workspace,
        )
    }

    /// Compare a Flat insertion candidate or request its ordinary key root.
    ///
    /// The heap loan ends before either scalar ordering or root admission is
    /// returned. No candidate word is retained by this context.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn prepare_map_update_flat_key_order(
        &self,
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
        self.borrow_mut().prepare_map_update_flat_key_order(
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

    /// Resume one bounded rooted map-update operand hash.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "the coordinator keeps exact owner, activation, root geometry, workspace, and budget explicit"
    )]
    pub fn start_or_resume_map_update_rooted_hash(
        &self,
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
        self.borrow_mut().start_or_resume_map_update_rooted_hash(
            lease,
            update_generation,
            root_role,
            roots,
            workspace,
            capability,
            work_budget,
        )
    }

    /// Start one source-preserving resident portable-hash cursor.
    #[doc(hidden)]
    pub fn start_portable_hash_session(
        &self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        algorithm: dreamvm_term::RegionSetPortableHashAlgorithm,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashSession,
        dreamvm_term::RegionSetPortableHashRejection,
    > {
        self.borrow_mut()
            .start_portable_hash_session(lease, source, algorithm)
    }

    /// Refresh one inventoried portable-hash cursor after collection.
    #[doc(hidden)]
    pub fn refresh_portable_hash_session_after_collection(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_term::RegionSetPortableHashSession,
    ) -> Result<usize, dreamvm_term::RegionSetPortableHashRejection> {
        self.borrow_mut()
            .refresh_portable_hash_session_after_collection(lease, session)
    }

    /// Advance one bounded resident portable-hash slice.
    #[doc(hidden)]
    pub fn advance_portable_hash_session(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_term::RegionSetPortableHashSession,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashProgress,
        dreamvm_term::RegionSetPortableHashRejection,
    > {
        self.borrow_mut()
            .advance_portable_hash_session(lease, session, work_budget)
    }

    /// Resume one bounded pair over exact map-update operand loci.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn start_or_resume_map_update_semantic_pair(
        &self,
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
        self.borrow_mut().start_or_resume_map_update_semantic_pair(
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

    /// Resume one yielding pair through the original process heap owner.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn start_or_resume_yielding_map_update_semantic_pair(
        &self,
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
        self.borrow_mut()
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
        &self,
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
        self.borrow_mut().start_or_resume_resident_map_snapshot(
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
        &self,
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
        self.borrow_mut()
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
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "the coordinator keeps exact owner, activation, root geometry, workspace, and budget explicit"
    )]
    pub fn start_or_resume_map_update_activated_hash(
        &self,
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
        self.borrow_mut().start_or_resume_map_update_activated_hash(
            lease,
            update_generation,
            activated_ordinal,
            workspace,
            capability,
            operand,
            work_budget,
        )
    }

    /// Complete one GetMapElements selection in the final lexical read before
    /// scheduler settlement.
    #[doc(hidden)]
    pub fn finish_get_map_elements_selection(
        &self,
        workspace: &mut dreamvm_term::PreparedLexicalSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        map: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
    ) -> Result<
        dreamvm_term::PreparedGetMapElementsSelectionBatch,
        dreamvm_term::PreparedLexicalSemanticWorkspaceRejection,
    > {
        self.borrow_mut()
            .finish_get_map_elements_selection(workspace, capability, map)
    }

    /// Install one active-writable result through a sealed complete rootset.
    ///
    /// The tail remains in `tail` on preparation failure. A lower install
    /// failure returns the exact tail in [`ResidentWritableAppendFailure`].
    #[doc(hidden)]
    pub fn install_active_writable_append<'roots>(
        &self,
        lease: &SchedulerTermLease,
        roots: dreamvm_gc::Rootset<'roots>,
        source_root_ordinal: usize,
        tail: &mut Option<OwnedBitstringBytes>,
        mode: RegionSetWritableAppendMode,
    ) -> Result<dreamvm_gc::ProcessRegionWritableAppendCommit, ResidentWritableAppendFailure> {
        self.borrow_mut()
            .prepare_active_writable_append_from_roots(
                lease,
                source_root_ordinal,
                tail,
                mode,
                roots,
            )
            .map_err(ResidentWritableAppendFailure::Preparation)?
            .install()
            .map_err(ResidentWritableAppendFailure::Install)
    }

    /// Fill one committed unpublished writer suffix allocation-free.
    #[doc(hidden)]
    pub fn finish_active_writable_tail(
        &self,
        writer: ExecutionWord,
        tail_start: u64,
        tail: &OwnedBitstringBytes,
    ) -> Result<(), RegionSetWritableTailFinishRejection> {
        self.borrow_mut()
            .finish_active_writable_tail(writer, tail_start, tail)
    }

    /// Retire one exact-capacity temporary writer before ordinary publication.
    #[doc(hidden)]
    pub fn finalize_fresh_writable_binary(
        &self,
        writer: ExecutionWord,
    ) -> Result<(), RegionSetWritableTailFinishRejection> {
        self.borrow_mut().finalize_fresh_writable_binary(writer)
    }

    /// Start one bounded immutable detach for a selected Rustler load-info root.
    #[doc(hidden)]
    pub fn start_resident_nif_init_detach(
        &self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
    ) -> Result<
        dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    > {
        self.start_owned_term_cohort_detach(lease, vec![source])
    }

    /// Advance a bounded turn of a selected load-info detach.
    #[doc(hidden)]
    pub fn advance_resident_nif_init_detach(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        budget: usize,
    ) -> dreamvm_gc::ProcessOwnedTermCohortDetachStep {
        self.advance_owned_term_cohort_detach_with_budget(lease, session, budget)
    }

    /// Finish one ready load-info detach and enforce exact-one cardinality.
    #[doc(hidden)]
    pub fn finish_resident_nif_init_detach(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> dreamvm_gc::ProcessOwnedTermCohortDetachStep<OwnedTerm> {
        let finish = self.finish_owned_term_cohort_detach(lease, session);
        let result = finish.result.and_then(|cohort| {
            let mut terms = cohort.into_terms();
            let source = terms.next().ok_or(
                dreamvm_gc::ProcessOwnedTermCohortDetachFailure::RootCardinality {
                    expected: 1,
                    observed: 0,
                },
            )?;
            if terms.next().is_some() {
                return Err(
                    dreamvm_gc::ProcessOwnedTermCohortDetachFailure::RootCardinality {
                        expected: 1,
                        observed: 2,
                    },
                );
            }
            Ok(source)
        });
        dreamvm_gc::ProcessOwnedTermCohortDetachStep {
            work_performed: finish.work_performed,
            result,
        }
    }

    pub(super) fn detach_owned_term_cohort(
        &self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> dreamvm_gc::ProcessOwnedTermCohortDetachStep<OwnedTermCohort> {
        self.borrow_mut()
            .detach_owned_term_cohort(lease, roots, retirement)
    }

    pub(super) fn start_owned_term_cohort_detach(
        &self,
        lease: &SchedulerTermLease,
        roots: Vec<ExecutionWord>,
    ) -> Result<
        dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    > {
        self.borrow_mut()
            .start_owned_term_cohort_detach(lease, roots)
    }

    pub(super) fn start_selected_send_cohort_detach(
        &self,
        lease: &SchedulerTermLease,
        roots: Vec<ExecutionWord>,
        roles: Vec<dreamvm_term::SelectedSendCopyRole>,
    ) -> Result<
        dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    > {
        self.borrow_mut()
            .start_selected_send_cohort_detach(lease, roots, roles)
    }

    /// Start the immutable paid roles of a native selected send.
    #[doc(hidden)]
    pub fn start_selected_owned_send_preparation(
        &self,
        lease: &SchedulerTermLease,
        roots: &mut Vec<OwnedTerm>,
        roles: Vec<dreamvm_term::SelectedSendCopyRole>,
    ) -> Result<
        dreamvm_gc::ProcessSelectedOwnedSendPreparation,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    > {
        self.borrow_mut()
            .start_selected_owned_send_preparation(lease, roots, roles)
    }

    /// Advance the existing native immutable paid-role preparation.
    #[doc(hidden)]
    pub fn advance_selected_owned_send_preparation_with_budget(
        &self,
        lease: &SchedulerTermLease,
        preparation: &mut dreamvm_gc::ProcessSelectedOwnedSendPreparation,
        budget: usize,
    ) -> dreamvm_gc::ProcessOwnedTermCohortDetachStep {
        self.borrow_mut()
            .advance_selected_owned_send_preparation_with_budget(lease, preparation, budget)
    }

    /// Publish the prepared native paid roles and their exact observation.
    #[doc(hidden)]
    pub fn finish_selected_owned_send_preparation(
        &self,
        lease: &SchedulerTermLease,
        preparation: &mut dreamvm_gc::ProcessSelectedOwnedSendPreparation,
    ) -> dreamvm_gc::ProcessOwnedTermCohortDetachStep<(
        Vec<OwnedTerm>,
        dreamvm_gc::ProcessSelectedSendCopyObservation,
    )> {
        self.borrow_mut()
            .finish_selected_owned_send_preparation(lease, preparation)
    }

    pub(super) fn advance_owned_term_cohort_detach_with_budget(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        budget: usize,
    ) -> dreamvm_gc::ProcessOwnedTermCohortDetachStep {
        self.borrow_mut()
            .advance_owned_term_cohort_detach_with_budget(lease, session, budget)
    }

    pub(super) fn finish_owned_term_cohort_detach(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> dreamvm_gc::ProcessOwnedTermCohortDetachStep<OwnedTermCohort> {
        self.borrow_mut()
            .finish_owned_term_cohort_detach(lease, session)
    }
}
