//! The yielding semantic pair loan.

#![forbid(unsafe_code)]

use super::*;

impl RegionSetOwner {
    /// Run one yielding map semantic pair under a single immutable owner loan.
    ///
    /// The loan retains only an immutable B5 source and private parent
    /// projection state. Root inventories and VM wire identities remain
    /// caller-provided and are refreshed for each advance and fulfillment.
    #[doc(hidden)]
    pub fn with_yielding_semantic_pair_loan<R>(
        &self,
        visit: impl for<'loan> FnOnce(&mut RegionSetSemanticPairLoan<'loan>) -> R,
    ) -> R {
        let mut loan = RegionSetSemanticPairLoan {
            owner: self,
            open_source: None,
            parent_projection_cache: RootedSemanticParentProjectionCache::new(),
            lexical_root_scan_identity: None,
            _thread_bound: core::marker::PhantomData,
        };
        visit(&mut loan)
    }
}

impl RegionSetSemanticPairLoan<'_> {
    /// Advance the existing pair workspace through this owner's source loan.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn advance(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        capability: &ActivatedModuleLiteralSemanticCapability<'_>,
        purpose: PreparedLexicalSemanticPurpose,
        left: PreparedLexicalSemanticOperandRef<'_>,
        left_resident_role: Option<usize>,
        left_activated_ordinal: Option<usize>,
        right: PreparedLexicalSemanticOperandRef<'_>,
        right_resident_role: Option<usize>,
        right_activated_ordinal: Option<usize>,
        work_budget: usize,
    ) -> Result<PreparedMapUpdateCandidateSemanticProgress, PreparedMapUpdateCandidateSemanticFailure>
    {
        self.advance_with_root_admission(
            lease,
            update_generation,
            workspace,
            roots,
            PreparedLexicalSemanticAuthority::Activated(capability),
            purpose,
            left,
            left_resident_role,
            left_activated_ordinal,
            right,
            right_resident_role,
            right_activated_ordinal,
            work_budget,
            true,
        )
    }

    /// Advance the pair while retaining the original single-root admission
    /// protocol.
    ///
    /// Interpreter lexical comparisons use this entrypoint because their
    /// holder admits and publishes one descendant at a time.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn advance_single_root(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        capability: &ActivatedModuleLiteralSemanticCapability<'_>,
        purpose: PreparedLexicalSemanticPurpose,
        left: PreparedLexicalSemanticOperandRef<'_>,
        left_resident_role: Option<usize>,
        left_activated_ordinal: Option<usize>,
        right: PreparedLexicalSemanticOperandRef<'_>,
        right_resident_role: Option<usize>,
        right_activated_ordinal: Option<usize>,
        work_budget: usize,
    ) -> Result<PreparedMapUpdateCandidateSemanticProgress, PreparedMapUpdateCandidateSemanticFailure>
    {
        self.advance_with_root_admission(
            lease,
            update_generation,
            workspace,
            roots,
            PreparedLexicalSemanticAuthority::Activated(capability),
            purpose,
            left,
            left_resident_role,
            left_activated_ordinal,
            right,
            right_resident_role,
            right_activated_ordinal,
            work_budget,
            false,
        )
    }

    /// Advance a lexical semantic pair and fulfill its exact descendant needs
    /// against the interpreter's existing collector-visible root bank.
    ///
    /// The two seed roots and the append-only bank remain owned by the caller.
    /// This method reserves and appends nil placeholders, projects children
    /// through this source loan, and binds each completed role before advancing
    /// again. No root word escapes the borrowed bank. The bank borrow ends with
    /// this call, before its caller may publish Pending or run collection.
    ///
    /// `allow_root_reservation` can refuse a requested capacity change. It does
    /// not receive the vector and cannot mutate roots; the term loan remains the
    /// sole writer. A refused two-slot reservation follows the existing
    /// pair-to-single downgrade path.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn advance_lexical_with_resident_root_bank(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        seed_roots: [ExecutionWord; 2],
        semantic_roots: &mut Vec<ExecutionWord>,
        capability: &ActivatedModuleLiteralSemanticCapability<'_>,
        purpose: PreparedLexicalSemanticPurpose,
        left: PreparedLexicalSemanticOperandRef<'_>,
        left_resident_role: Option<usize>,
        left_activated_ordinal: Option<usize>,
        right: PreparedLexicalSemanticOperandRef<'_>,
        right_resident_role: Option<usize>,
        right_activated_ordinal: Option<usize>,
        work_budget: usize,
        allow_root_reservation: impl FnMut(usize) -> bool,
    ) -> Result<
        PreparedMapUpdateCandidateSemanticRootBankStep,
        PreparedMapUpdateCandidateSemanticRootBankFailure,
    > {
        self.advance_with_resident_root_bank(
            lease,
            update_generation,
            workspace,
            seed_roots,
            semantic_roots,
            PreparedLexicalSemanticAuthority::Activated(capability),
            purpose,
            left,
            left_resident_role,
            left_activated_ordinal,
            right,
            right_resident_role,
            right_activated_ordinal,
            work_budget,
            allow_root_reservation,
        )
    }

    pub(super) fn fulfill_lexical_root_bank_child(
        &mut self,
        identity: &RegionRootScanIdentity,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
        placeholder: &mut ExecutionWord,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        RegionSetOwner::validate_map_update_resident_semantic_root_fulfillment(
            update_generation,
            source_role,
            need,
            placeholder,
        )?;
        self.owner
            .fulfill_map_update_resident_semantic_root_with_identity_prequalified(
                identity,
                source,
                source_role,
                need,
                placeholder,
                &mut self.open_source,
            )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn advance_with_root_admission(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        authority: PreparedLexicalSemanticAuthority<'_, '_>,
        purpose: PreparedLexicalSemanticPurpose,
        left: PreparedLexicalSemanticOperandRef<'_>,
        left_resident_role: Option<usize>,
        left_activated_ordinal: Option<usize>,
        right: PreparedLexicalSemanticOperandRef<'_>,
        right_resident_role: Option<usize>,
        right_activated_ordinal: Option<usize>,
        work_budget: usize,
        allow_root_pair: bool,
    ) -> Result<PreparedMapUpdateCandidateSemanticProgress, PreparedMapUpdateCandidateSemanticFailure>
    {
        let mut wire_identity = None;
        self.owner.start_or_resume_map_update_semantic_pair_inner(
            lease,
            update_generation,
            workspace,
            roots,
            authority,
            purpose,
            left,
            left_resident_role,
            left_activated_ordinal,
            right,
            right_resident_role,
            right_activated_ordinal,
            work_budget,
            allow_root_pair,
            &mut self.open_source,
            &mut self.parent_projection_cache,
            &mut wire_identity,
        )
    }

    /// Fulfill one exact current descendant need through the same source loan.
    #[doc(hidden)]
    pub fn fulfill(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
        placeholder: &mut ExecutionWord,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        RegionSetOwner::validate_map_update_resident_semantic_root_fulfillment(
            update_generation,
            source_role,
            need,
            placeholder,
        )?;
        let identity = self
            .owner
            .root_scan_identity(lease)
            .map_err(PreparedMapUpdateSemanticPlanRejection::TermDomain)?;
        self.owner
            .fulfill_map_update_resident_semantic_root_with_identity(
                &identity,
                source,
                source_role,
                need,
                placeholder,
                &mut self.open_source,
            )
    }

    /// Fulfill one exact lexical descendant need through the same source loan.
    ///
    /// The current module capability remains part of qualification, and the
    /// reader opened by an earlier advance remains private to this loan.
    #[allow(
        clippy::too_many_arguments,
        reason = "fulfillment qualifies each exact source and pending role"
    )]
    #[doc(hidden)]
    pub fn fulfill_lexical(
        &mut self,
        lease: &SchedulerTermLease,
        capability: &ActivatedModuleLiteralSemanticCapability<'_>,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
        placeholder: &mut ExecutionWord,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        RegionSetOwner::validate_map_update_resident_semantic_root_fulfillment(
            update_generation,
            source_role,
            need,
            placeholder,
        )?;
        if !lease.belongs_to_vm(capability.vm()) {
            return Err(PreparedMapUpdateSemanticPlanRejection::TermDomain(
                TermDomainClockRejection::DomainMismatch,
            ));
        }
        let identity = self
            .owner
            .lexical_root_scan_identity(capability.vm())
            .map_err(PreparedMapUpdateSemanticPlanRejection::TermDomain)?;
        self.owner
            .fulfill_map_update_resident_semantic_root_with_identity(
                &identity,
                source,
                source_role,
                need,
                placeholder,
                &mut self.open_source,
            )
    }
}
