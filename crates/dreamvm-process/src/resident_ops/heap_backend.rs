//! Lifetime-erasing heap backends: `CurrentProcessHeapBackend` and `ProcessTermLender`.

use super::*;

impl CurrentProcessHeapBackend for dreamvm_gc::ProcessTermScope<'_> {
    fn try_binary_match_source_tail_build(
        &mut self,
        lease: &SchedulerTermLease,
        word: ExecutionWord,
        prepare: &mut dyn for<'source> FnMut(
            Result<
                Option<dreamvm_term::ResidentBinaryMatchSource<'source>>,
                dreamvm_term::RegionSetTermBuildRejection,
            >,
        ) -> Result<
            dreamvm_term::PreparedResidentBinaryMatchCompletion,
            (),
        >,
    ) -> Result<
        Result<Option<dreamvm_gc::ProcessRegionTermTailBuildAttempt>, ()>,
        dreamvm_term::RegionSetTermBuildRejection,
    > {
        dreamvm_gc::ProcessTermScope::try_binary_match_source_tail_build(self, lease, word, prepare)
    }

    fn with_fitting_send_source(
        &mut self,
        visit: &mut dyn FnMut(&mut dreamvm_gc::ProcessTermScope<'_>),
    ) {
        visit(self);
    }

    fn with_yielding_semantic_pair_loan(
        &mut self,
        visit: &mut dyn for<'loan> FnMut(&mut dreamvm_term::RegionSetSemanticPairLoan<'loan>),
    ) {
        dreamvm_gc::ProcessTermScope::with_yielding_semantic_pair_loan(self, |loan| visit(loan));
    }

    fn with_term_read_loan(
        &mut self,
        visit: &mut dyn for<'loan> FnMut(&dreamvm_term::RegionSetTermReadLoan<'loan>),
    ) {
        dreamvm_gc::ProcessTermScope::with_term_read_loan(self, |loan| visit(loan));
    }

    fn try_rooted_cons_build(
        &mut self,
        lease: &SchedulerTermLease,
        prepare: &mut dyn FnMut(
            &mut dreamvm_term::RegionSetConsBuildLoan<'_>,
        ) -> Result<[ExecutionWord; 2], ()>,
    ) -> Result<
        Result<Option<dreamvm_gc::ProcessBuiltTerm>, ()>,
        dreamvm_term::RegionSetTermBuildRejection,
    > {
        dreamvm_gc::ProcessTermScope::try_rooted_cons_build(self, lease, |loan| prepare(loan))
    }

    fn try_rooted_tuple_build(
        &mut self,
        lease: &SchedulerTermLease,
        prepare: &mut dyn FnMut(&mut dreamvm_term::RegionSetTupleBuildLoan<'_>) -> Result<(), ()>,
    ) -> Result<
        Result<Option<dreamvm_gc::ProcessBuiltTerm>, ()>,
        dreamvm_term::RegionSetTermBuildRejection,
    > {
        dreamvm_gc::ProcessTermScope::try_rooted_tuple_build(self, lease, |loan| prepare(loan))
    }

    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the original canonical plan or prepared receipt"
    )]
    fn try_stateless_term_tail_build(
        &mut self,
        lease: &SchedulerTermLease,
        plan: dreamvm_term::PreparedTermBuildPlan,
        pins: Vec<dreamvm_term::RegionSetPinnedTerm>,
        atoms: &dreamvm_atom_table::AtomTable,
    ) -> Result<
        dreamvm_gc::ProcessRegionTermTailBuildAttempt,
        dreamvm_gc::ProcessRegionTermTailBuildFailure<dreamvm_atom_table::AtomTableError>,
    > {
        self.try_term_tail_build(lease, plan, pins, |atom: erly_symbols::Atom| {
            atoms.intern(atom.as_str())
        })
    }

    #[allow(
        clippy::type_complexity,
        clippy::result_large_err,
        reason = "the original selection remains owned on miss and refusal"
    )]
    fn try_install_resident_get_map_elements_selection(
        &mut self,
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
        dreamvm_gc::ProcessTermScope::try_install_resident_get_map_elements_selection(
            self, lease, selection, capability,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::result_large_err,
        reason = "the original point and promotion remain owned on refusal"
    )]
    fn try_install_nonmoving_map_update_point(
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
        dreamvm_gc::ProcessRegionMapUpdatePointAttempt,
        dreamvm_gc::ProcessRegionMapUpdatePointFailure<core::convert::Infallible>,
    > {
        dreamvm_gc::ProcessTermScope::try_install_nonmoving_map_update_point(
            self,
            lease,
            update_generation,
            current_map,
            key,
            value,
            hash,
            route,
            promotion,
        )
    }

    fn nil(&self) -> ExecutionWord {
        self.nil()
    }

    fn reused_module_literal_word(
        &self,
        selection: &dreamvm_term::ActivatedModuleLiteralSelection<'_>,
    ) -> Option<ExecutionWord> {
        dreamvm_gc::ProcessTermScope::reused_module_literal_word(self, selection)
    }

    fn small_word(&self, value: i64) -> Result<ExecutionWord, dreamvm_term::ExecutionWordError> {
        self.small(value)
    }

    fn atom_word(
        &self,
        atom: &AtomIndex,
    ) -> Result<ExecutionWord, dreamvm_term::ExecutionWordError> {
        self.atom(atom)
    }

    fn project_list_cell_into(
        &mut self,
        source_slot: &mut ExecutionWord,
        head_slot: &mut ExecutionWord,
    ) -> Result<
        dreamvm_term::RegionSetResidentListCell,
        dreamvm_term::RegionSetTermProjectionRejection,
    > {
        self.project_list_cell_into(source_slot, head_slot)
    }

    fn project_tuple_element_into(
        &mut self,
        tuple: ExecutionWord,
        index: usize,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, dreamvm_term::RegionSetTermProjectionRejection> {
        self.project_tuple_element_into(tuple, index, output_slot)
    }

    fn project_fun_environment_into(
        &mut self,
        fun: ExecutionWord,
        output_slots: &mut [ExecutionWord],
    ) -> Result<bool, dreamvm_term::RegionSetTermProjectionRejection> {
        self.project_fun_environment_into(fun, output_slots)
    }

    fn project_fun_environment_element_into(
        &mut self,
        fun: ExecutionWord,
        index: usize,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, dreamvm_term::RegionSetFunEnvironmentProjectionRejection> {
        self.project_fun_environment_element_into(fun, index, output_slot)
    }

    fn project_native_record_fields_into(
        &mut self,
        record: ExecutionWord,
        fields: &[AtomIndex],
        output_slots: &mut [ExecutionWord],
    ) -> Result<bool, dreamvm_term::RegionSetTermProjectionRejection> {
        self.project_native_record_fields_into(record, fields, output_slots)
    }

    fn project_native_record_field_into(
        &mut self,
        record: ExecutionWord,
        identity: &dreamvm_term::RegionSetNativeRecordFieldIdentity,
        field: &AtomIndex,
        output_slot: &mut ExecutionWord,
    ) -> Result<
        dreamvm_term::RegionSetNativeRecordFieldProjection,
        dreamvm_term::RegionSetTermProjectionRejection,
    > {
        self.project_native_record_field_into(record, identity, field, output_slot)
    }

    fn committed_allocation_words(&self) -> u64 {
        dreamvm_gc::ProcessTermScope::committed_allocation_words(self)
    }

    fn observation(&self) -> ProcessHeapObservation {
        ProcessHeapObservation::from_gc(self.observation())
    }

    fn set_max_minor_gcs(&mut self, value: u16) {
        self.set_max_minor_gcs(value);
    }

    fn set_min_bin_vheap_size(&mut self, value: usize) -> usize {
        self.set_min_bin_vheap_size(value)
    }

    fn with_atom_word(&mut self, atom: &AtomIndex, install: &mut dyn FnMut(ExecutionWord)) {
        let word = self
            .atom(atom)
            .expect("an AtomIndex always fits the execution-word atom payload");
        install(word);
    }

    fn with_term_ref(
        &mut self,
        word: ExecutionWord,
        read: &mut dyn for<'term> FnMut(RegionSetTermRef<'term>),
    ) -> Result<(), RegionSetTermRefRejection> {
        self.with_term_ref(word, read)
    }

    fn owner_lexical_class(
        &mut self,
        word: ExecutionWord,
    ) -> Result<
        Result<dreamvm_term::LexicalTermClass, dreamvm_term::RegionSetTermProjectionRejection>,
        RegionSetTermRefRejection,
    > {
        dreamvm_gc::ProcessTermScope::owner_lexical_class(self, word)
    }

    fn owner_lexical_small(
        &mut self,
        word: ExecutionWord,
    ) -> Result<Option<i64>, RegionSetTermRefRejection> {
        dreamvm_gc::ProcessTermScope::owner_lexical_small(self, word)
    }

    fn owner_lexical_exact_probe(
        &mut self,
        word: ExecutionWord,
    ) -> Result<
        Result<dreamvm_term::RegionSetExactProbe, dreamvm_term::RegionSetTermProjectionRejection>,
        RegionSetTermRefRejection,
    > {
        dreamvm_gc::ProcessTermScope::owner_lexical_exact_probe(self, word)
    }

    fn with_term_ref_pair(
        &mut self,
        left: ExecutionWord,
        right: ExecutionWord,
        read: &mut dyn for<'term> FnMut(RegionSetTermRef<'term>, RegionSetTermRef<'term>),
    ) -> Result<(), RegionSetTermRefRejection> {
        self.with_term_ref_pair(left, right, read)
    }

    fn start_or_resume_lexical_semantic_pair(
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
        self.start_or_resume_lexical_semantic_pair(
            workspace,
            capability,
            purpose,
            left,
            right,
            work_budget,
        )
    }

    fn start_or_resume_lexical_semantic_hash(
        &mut self,
        workspace: &mut dreamvm_term::PreparedLexicalSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        operand: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedLexicalSemanticWorkspaceProgress,
        dreamvm_term::PreparedLexicalSemanticWorkspaceFailure,
    > {
        self.start_or_resume_lexical_semantic_hash(workspace, capability, operand, work_budget)
    }

    fn prepare_map_update_semantic_plan_receipt(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.prepare_map_update_semantic_plan_receipt(lease, source, update_generation, source_role)
    }

    fn map_update_source_kind(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateSourceKind,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.map_update_source_kind(lease, source)
    }

    fn map_update_flat_pair_count(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
    ) -> Result<usize, dreamvm_term::PreparedMapUpdateSemanticPlanRejection> {
        self.map_update_flat_pair_count(lease, source)
    }

    fn prepare_map_update_flat_key_root_need(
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
        self.prepare_map_update_flat_key_root_need(
            lease,
            update_generation,
            source_role,
            source,
            pair,
            workspace,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_map_update_flat_key_order(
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
        self.prepare_map_update_flat_key_order(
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

    fn map_update_candidate_count(
        &mut self,
        lease: &SchedulerTermLease,
        receipt: &dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
    ) -> Result<usize, dreamvm_term::PreparedMapUpdateSemanticPlanRejection> {
        self.map_update_candidate_count(
            lease,
            receipt,
            source,
            update_generation,
            source_role,
            hash,
        )
    }

    fn map_update_candidate_route_report(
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
        self.map_update_candidate_route_report(
            lease,
            receipt,
            source,
            update_generation,
            source_role,
            hash,
        )
    }

    fn prepare_map_update_resident_semantic_root_need(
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
        self.prepare_map_update_resident_semantic_root_need(
            lease,
            receipt,
            source,
            update_generation,
            source_role,
            hash,
            candidate,
        )
    }

    fn start_or_resume_map_update_candidate_equality(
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
        self.start_or_resume_map_update_candidate_equality(
            lease,
            receipt,
            source,
            update_generation,
            source_role,
            hash,
            candidate,
            workspace,
            resident_roots,
            capability,
            incoming,
            incoming_role,
            resident_candidate,
            resident_candidate_role,
            work_budget,
        )
    }

    fn start_or_resume_map_update_rooted_hash(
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
        self.start_or_resume_map_update_rooted_hash(
            lease,
            update_generation,
            root_role,
            roots,
            workspace,
            capability,
            work_budget,
        )
    }

    fn start_portable_hash_session(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        algorithm: dreamvm_term::RegionSetPortableHashAlgorithm,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashSession,
        dreamvm_term::RegionSetPortableHashRejection,
    > {
        self.start_portable_hash_session(lease, source, algorithm)
    }

    fn refresh_portable_hash_session_after_collection(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_term::RegionSetPortableHashSession,
    ) -> Result<usize, dreamvm_term::RegionSetPortableHashRejection> {
        self.refresh_portable_hash_session_after_collection(lease, session)
    }

    fn advance_portable_hash_session(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_term::RegionSetPortableHashSession,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashProgress,
        dreamvm_term::RegionSetPortableHashRejection,
    > {
        self.advance_portable_hash_session(lease, session, work_budget)
    }

    fn start_or_resume_map_update_semantic_pair(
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
        self.start_or_resume_map_update_semantic_pair(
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

    fn start_or_resume_yielding_map_update_semantic_pair(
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
        self.start_or_resume_yielding_map_update_semantic_pair(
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

    fn start_or_resume_resident_map_snapshot(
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
        self.start_or_resume_resident_map_snapshot(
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

    fn finish_map_update_get_map_elements_selection(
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
        self.finish_map_update_get_map_elements_selection(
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

    fn start_or_resume_map_update_activated_hash(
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
        self.start_or_resume_map_update_activated_hash(
            lease,
            update_generation,
            activated_ordinal,
            workspace,
            capability,
            operand,
            work_budget,
        )
    }

    fn finish_get_map_elements_selection(
        &mut self,
        workspace: &mut dreamvm_term::PreparedLexicalSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        map: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
    ) -> Result<
        dreamvm_term::PreparedGetMapElementsSelectionBatch,
        dreamvm_term::PreparedLexicalSemanticWorkspaceRejection,
    > {
        self.finish_get_map_elements_selection(workspace, capability, map)
    }

    fn install_active_writable_append<'roots>(
        &mut self,
        lease: &SchedulerTermLease,
        roots: dreamvm_gc::Rootset<'roots>,
        source_root_ordinal: usize,
        tail: &mut Option<OwnedBitstringBytes>,
        mode: RegionSetWritableAppendMode,
    ) -> Result<dreamvm_gc::ProcessRegionWritableAppendCommit, ResidentWritableAppendFailure> {
        self.prepare_active_writable_append_from_roots(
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

    fn finish_active_writable_tail(
        &mut self,
        writer: ExecutionWord,
        tail_start: u64,
        tail: OwnedBitstringBytes,
    ) -> Result<(), RegionSetWritableTailFinishRejection> {
        self.finish_active_writable_tail(writer, tail_start, tail)
    }

    fn finalize_fresh_writable_binary(
        &mut self,
        writer: ExecutionWord,
    ) -> Result<(), RegionSetWritableTailFinishRejection> {
        self.finalize_fresh_writable_binary(writer)
    }

    fn detach_owned_term_cohort(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
    ) -> Result<OwnedTermCohort, dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.detach_owned_term_cohort(lease, roots)
    }

    fn start_owned_term_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
    ) -> Result<
        dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    > {
        self.start_owned_term_cohort_detach(lease, roots)
    }

    fn advance_owned_term_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<
        dreamvm_gc::ProcessOwnedTermCohortDetachProgress,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    > {
        self.advance_owned_term_cohort_detach(lease, session)
    }

    fn reserve_owned_term_cohort_detach_capacity(
        &mut self,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: dreamvm_term::RegionSetFragmentDetachCapacityNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.reserve_owned_term_cohort_detach_capacity(session, need)
    }

    fn prepare_owned_term_cohort_detach_semantic_root(
        &mut self,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.prepare_owned_term_cohort_detach_semantic_root(session, need)
    }

    fn fulfill_owned_term_cohort_detach_semantic_root(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.fulfill_owned_term_cohort_detach_semantic_root(lease, session, need)
    }

    fn refresh_owned_term_cohort_detach_after_collection(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<usize, dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.refresh_owned_term_cohort_detach_after_collection(lease, session)
    }

    fn finish_owned_term_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        session: dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<OwnedTermCohort, dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.finish_owned_term_cohort_detach(lease, session)
    }
}

impl ProcessTermLender for ProcessTermContext<'_> {
    fn with_fitting_send_source(
        &self,
        visit: &mut dyn FnMut(&mut dreamvm_gc::ProcessTermScope<'_>),
    ) {
        self.heap.borrow_mut().with_fitting_send_source(visit);
    }

    fn nil(&self) -> ExecutionWord {
        ProcessTermContext::nil(self)
    }

    fn observation(&self) -> ProcessHeapObservation {
        ProcessTermContext::observation(self)
    }

    fn set_max_minor_gcs(&self, value: u16) {
        ProcessTermContext::set_max_minor_gcs(self, value);
    }

    fn set_min_bin_vheap_size(&self, value: usize) -> usize {
        ProcessTermContext::set_min_bin_vheap_size(self, value)
    }

    fn with_atom_word(&self, atom: &AtomIndex, install: &mut dyn FnMut(ExecutionWord)) {
        ProcessTermContext::with_atom_word(self, atom, install);
    }

    fn with_term_ref(
        &self,
        word: ExecutionWord,
        read: &mut dyn for<'term> FnMut(RegionSetTermRef<'term>),
    ) -> Result<(), RegionSetTermRefRejection> {
        ProcessTermContext::with_term_ref(self, word, read)
    }

    fn with_term_ref_pair(
        &self,
        left: ExecutionWord,
        right: ExecutionWord,
        read: &mut dyn for<'term> FnMut(RegionSetTermRef<'term>, RegionSetTermRef<'term>),
    ) -> Result<(), RegionSetTermRefRejection> {
        ProcessTermContext::with_term_ref_pair(self, left, right, read)
    }

    fn start_owned_term_cohort_detach(
        &self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
    ) -> Result<
        dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    > {
        ProcessTermContext::start_owned_term_cohort_detach(self, lease, roots)
    }

    fn advance_owned_term_cohort_detach(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<
        dreamvm_gc::ProcessOwnedTermCohortDetachProgress,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    > {
        ProcessTermContext::advance_owned_term_cohort_detach(self, lease, session)
    }

    fn reserve_owned_term_cohort_detach_capacity(
        &self,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: dreamvm_term::RegionSetFragmentDetachCapacityNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        ProcessTermContext::reserve_owned_term_cohort_detach_capacity(self, session, need)
    }

    fn prepare_owned_term_cohort_detach_semantic_root(
        &self,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        ProcessTermContext::prepare_owned_term_cohort_detach_semantic_root(self, session, need)
    }

    fn fulfill_owned_term_cohort_detach_semantic_root(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        ProcessTermContext::fulfill_owned_term_cohort_detach_semantic_root(
            self, lease, session, need,
        )
    }

    fn refresh_owned_term_cohort_detach_after_collection(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<usize, dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        ProcessTermContext::refresh_owned_term_cohort_detach_after_collection(self, lease, session)
    }

    fn finish_owned_term_cohort_detach(
        &self,
        lease: &SchedulerTermLease,
        session: dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<OwnedTermCohort, dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        ProcessTermContext::finish_owned_term_cohort_detach(self, lease, session)
    }
}
