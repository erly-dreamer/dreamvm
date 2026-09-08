//! Bounded logical-register liveness for backend-dataflow statepoints.
//!
//! The producer in this module is intentionally shadow-only. It can discharge
//! the logical-register portion of whole-instruction `BackendDataflow` inputs,
//! then presents otherwise empty compiler evidence to the static verifier. Its
//! public shape is therefore a rejection packet, never a certificate or native
//! admission decision.

use std::mem::size_of;

use dreamvm_ir::{
    CompilerExecutionIr, ExecutionStatepoint, FrameRestore, FrameTransfer, InstructionOffset,
    InstructionReachability, InstructionSource, InstructionSubsite, Register, StatepointRoots,
    UnresolvedOutcomeProof, XRegisterClobber,
};

use super::{
    CompilerDataflowRootResult, CompilerDataflowRootTiming, StatepointCompilerResult,
    StatepointSchemaRejection, verify_statepoint_schema,
};

/// Maximum analysis-owned collection storage in one shadow liveness pass.
///
/// The limit is independent of the loader's broader module limit because a
/// rejected native analysis always retains interpreter execution as the
/// semantic fallback. It bounds malformed sparse-register and graph products
/// before the dense matrix is allocated.
const MAX_ANALYSIS_STORAGE_BYTES: usize = 256 * 1024 * 1024;

/// Maximum deterministic work units spent by one shadow liveness pass.
const MAX_ANALYSIS_WORK_UNITS: usize = 100_000_000;

/// Exact counters and bounded storage from one backend-dataflow audit.
///
/// Per-region requested-byte counters describe logical element payloads. The
/// aggregate retained and peak counters charge allocator-visible `Vec`
/// capacities after reservation. All counters exclude allocator headers and
/// byte-level rounding that Rust's collection APIs do not expose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BackendDataflowObservation {
    /// Canonical instructions, including unreachable residuals.
    pub canonical_instructions: usize,
    /// Reachable instructions analyzed.
    pub reachable_instructions: usize,
    /// Unreachable residual instructions skipped.
    pub unreachable_instructions: usize,
    /// Instructions whose reachability depends on an unresolved proof.
    pub proof_dependent_instructions: usize,
    /// Reachable CFG actions.
    pub cfg_actions: usize,
    /// Whole-instruction backend-dataflow sites requested by semantic IR.
    pub backend_dataflow_sites: usize,
    /// Backend-dataflow requests at unsupported internal subsites.
    pub internal_subsite_requests: usize,
    /// Canonical registers participating in the dense analysis.
    pub register_vocabulary_entries: usize,
    /// Logical-register fact entries scanned before deduplication.
    pub register_fact_entries: usize,
    /// Registers added by closing the vocabulary under exact frame mappings.
    pub vocabulary_closure_entries: usize,
    /// Deterministic frame-mapping closure scans.
    pub vocabulary_closure_visits: usize,
    /// Frame-mapping closure rounds that added at least one register.
    pub vocabulary_closure_rounds: usize,
    /// Worklist node pops.
    pub worklist_pops: usize,
    /// Predecessors requeued after a live-in change.
    pub predecessor_requeues: usize,
    /// Outcome transfers evaluated.
    pub transfer_evaluations: usize,
    /// Term-use entries visited while evaluating nodes.
    pub term_use_visits: usize,
    /// Outcome definition entries compared against live values.
    pub term_definition_visits: usize,
    /// X-register clobber facts evaluated.
    pub x_clobber_visits: usize,
    /// Y-register frame mappings evaluated.
    pub frame_remap_visits: usize,
    /// Bitset word updates performed while unioning live values.
    pub bitset_word_unions: usize,
    /// Bitset words compared against the prior fixed-point state.
    pub bitset_word_comparisons: usize,
    /// Live-in sets changed by the fixed-point pass.
    pub live_in_changes: usize,
    /// Exact logical roots emitted across supported sites.
    pub roots_emitted: usize,
    /// Supported sites whose exact root inventory is empty.
    pub empty_root_results: usize,
    /// Preserve frame transfers observed.
    pub preserve_transfers: usize,
    /// Open frame transfers observed.
    pub open_transfers: usize,
    /// Close frame transfers observed.
    pub close_transfers: usize,
    /// Trim frame transfers observed.
    pub trim_transfers: usize,
    /// Restore transfers observed with an exact source relation.
    pub restore_transfers: usize,
    /// Proof-dependent frame transfers rejected.
    pub proof_dependent_transfers: usize,
    /// Total analysis blockers found before retention truncation.
    pub analysis_blockers: usize,
    /// Detailed blockers omitted from the bounded packet.
    pub omitted_analysis_blockers: usize,
    /// Deterministic work units consumed.
    pub work_units: usize,
    /// Size of the audit observation owner.
    pub observation_owner_bytes: usize,
    /// Requested bytes for the canonical register vocabulary.
    pub register_vocabulary_requested_bytes: usize,
    /// Capacity bytes retained by the register vocabulary.
    pub register_vocabulary_capacity_bytes: usize,
    /// Requested bytes for the live-in bitset matrix.
    pub live_in_bitset_requested_bytes: usize,
    /// Requested bytes for source-to-row and row-to-source indexes.
    pub row_index_requested_bytes: usize,
    /// Requested bytes for predecessor vector owners.
    pub predecessor_owner_requested_bytes: usize,
    /// Requested bytes for temporary predecessor counts.
    pub predecessor_count_requested_bytes: usize,
    /// Requested bytes for canonical predecessor payload entries.
    pub predecessor_payload_requested_bytes: usize,
    /// Requested bytes for pre-dedup predecessor payload reservations.
    pub predecessor_payload_reservation_bytes: usize,
    /// Allocator-visible capacity peak while closing the register vocabulary.
    pub vocabulary_closure_peak_capacity_bytes: usize,
    /// Requested bytes for the bounded work stack and membership bytes.
    pub worklist_requested_bytes: usize,
    /// Requested bytes for the reusable bitset scratch row.
    pub scratch_requested_bytes: usize,
    /// Requested bytes for returned site-root owners.
    pub output_owner_requested_bytes: usize,
    /// Allocator-visible capacity for returned site-root owners.
    pub output_owner_capacity_bytes: usize,
    /// Requested bytes for returned logical-root arrays.
    pub output_root_requested_bytes: usize,
    /// Allocator-visible capacity for returned logical-root arrays.
    pub output_root_capacity_bytes: usize,
    /// Requested bytes for verifier-only partial result owners.
    pub partial_result_owner_requested_bytes: usize,
    /// Allocator-visible capacity for verifier-only partial result owners.
    pub partial_result_owner_capacity_bytes: usize,
    /// Requested bytes cloned into verifier-only partial results.
    pub partial_result_payload_requested_bytes: usize,
    /// Allocator-visible capacity cloned into verifier-only partial results.
    pub partial_result_payload_capacity_bytes: usize,
    /// Capacity retained while fixed analysis storage and output coexist.
    pub analysis_phase_capacity_bytes: usize,
    /// Capacity retained while returned sites and partial results coexist.
    pub partial_phase_capacity_bytes: usize,
    /// Concurrent allocator-visible capacity at the latest boundary.
    pub retained_capacity_bytes: usize,
    /// Monotonic allocator-visible capacity peak checked against the limit.
    pub peak_capacity_bytes: usize,
}

impl BackendDataflowObservation {
    fn new(execution: &CompilerExecutionIr) -> Self {
        Self {
            canonical_instructions: execution.instructions().len(),
            reachable_instructions: 0,
            unreachable_instructions: 0,
            proof_dependent_instructions: 0,
            cfg_actions: 0,
            backend_dataflow_sites: 0,
            internal_subsite_requests: 0,
            register_vocabulary_entries: 0,
            register_fact_entries: 0,
            vocabulary_closure_entries: 0,
            vocabulary_closure_visits: 0,
            vocabulary_closure_rounds: 0,
            worklist_pops: 0,
            predecessor_requeues: 0,
            transfer_evaluations: 0,
            term_use_visits: 0,
            term_definition_visits: 0,
            x_clobber_visits: 0,
            frame_remap_visits: 0,
            bitset_word_unions: 0,
            bitset_word_comparisons: 0,
            live_in_changes: 0,
            roots_emitted: 0,
            empty_root_results: 0,
            preserve_transfers: 0,
            open_transfers: 0,
            close_transfers: 0,
            trim_transfers: 0,
            restore_transfers: 0,
            proof_dependent_transfers: 0,
            analysis_blockers: 0,
            omitted_analysis_blockers: 0,
            work_units: 0,
            observation_owner_bytes: size_of::<Self>(),
            register_vocabulary_requested_bytes: 0,
            register_vocabulary_capacity_bytes: 0,
            live_in_bitset_requested_bytes: 0,
            row_index_requested_bytes: 0,
            predecessor_owner_requested_bytes: 0,
            predecessor_count_requested_bytes: 0,
            predecessor_payload_requested_bytes: 0,
            predecessor_payload_reservation_bytes: 0,
            vocabulary_closure_peak_capacity_bytes: 0,
            worklist_requested_bytes: 0,
            scratch_requested_bytes: 0,
            output_owner_requested_bytes: 0,
            output_owner_capacity_bytes: 0,
            output_root_requested_bytes: 0,
            output_root_capacity_bytes: 0,
            partial_result_owner_requested_bytes: 0,
            partial_result_owner_capacity_bytes: 0,
            partial_result_payload_requested_bytes: 0,
            partial_result_payload_capacity_bytes: 0,
            analysis_phase_capacity_bytes: 0,
            partial_phase_capacity_bytes: 0,
            retained_capacity_bytes: size_of::<Self>(),
            peak_capacity_bytes: size_of::<Self>(),
        }
    }
}

/// Bounded accounting for analysis-owned allocations that are simultaneously
/// live at one point in the shadow producer.
///
/// The owner records allocator-visible `Vec` capacity after a successful
/// reservation. Admission is checked before a reservation, but it does not
/// change retained state until that reservation has succeeded.
#[derive(Debug, Clone, Copy)]
struct AnalysisMemoryLedger {
    retained_bytes: usize,
    peak_bytes: usize,
    limit_bytes: usize,
    #[cfg(test)]
    reservation_failure: Option<ReservationFailureInjection>,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy)]
struct ReservationFailureInjection {
    region: &'static str,
    successful_matches_before_failure: usize,
}

impl AnalysisMemoryLedger {
    const fn new(observation_owner_bytes: usize, limit_bytes: usize) -> Self {
        Self {
            retained_bytes: observation_owner_bytes,
            peak_bytes: observation_owner_bytes,
            limit_bytes,
            #[cfg(test)]
            reservation_failure: None,
        }
    }

    #[cfg(test)]
    fn inject_reservation_failure(
        &mut self,
        region: &'static str,
        successful_matches_before_failure: usize,
    ) {
        self.reservation_failure = Some(ReservationFailureInjection {
            region,
            successful_matches_before_failure,
        });
    }

    #[cfg(test)]
    fn should_fail_reservation(&mut self, region: &'static str, requested_bytes: usize) -> bool {
        if requested_bytes == 0 {
            return false;
        }
        let Some(injection) = self.reservation_failure.as_mut() else {
            return false;
        };
        if injection.region != region {
            return false;
        }
        if injection.successful_matches_before_failure > 0 {
            injection.successful_matches_before_failure -= 1;
            return false;
        }
        self.reservation_failure = None;
        true
    }

    fn preflight_add(
        &self,
        bytes: usize,
        region: &'static str,
    ) -> Result<(), BackendDataflowAnalysisBlocker> {
        let retained = self
            .retained_bytes
            .checked_add(bytes)
            .ok_or(BackendDataflowAnalysisBlocker::RequestedMemoryOverflow { region })?;
        self.check_limit(retained)
    }

    fn retain_after_reservation(
        &mut self,
        bytes: usize,
        region: &'static str,
    ) -> Result<(), BackendDataflowAnalysisBlocker> {
        let retained = self
            .retained_bytes
            .checked_add(bytes)
            .ok_or(BackendDataflowAnalysisBlocker::RequestedMemoryOverflow { region })?;
        self.peak_bytes = self.peak_bytes.max(retained);
        self.check_limit(retained)?;
        self.retained_bytes = retained;
        Ok(())
    }

    fn release(
        &mut self,
        bytes: usize,
        quantity: &'static str,
    ) -> Result<(), BackendDataflowAnalysisBlocker> {
        self.retained_bytes = self
            .retained_bytes
            .checked_sub(bytes)
            .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow { quantity })?;
        Ok(())
    }

    fn replace_after_reallocation(
        &mut self,
        old_bytes: usize,
        new_bytes: usize,
        region: &'static str,
    ) -> Result<(), BackendDataflowAnalysisBlocker> {
        if old_bytes == new_bytes {
            return Ok(());
        }
        let transient = self
            .retained_bytes
            .checked_add(new_bytes)
            .ok_or(BackendDataflowAnalysisBlocker::RequestedMemoryOverflow { region })?;
        self.peak_bytes = self.peak_bytes.max(transient);
        self.check_limit(transient)?;
        let retained = self
            .retained_bytes
            .checked_sub(old_bytes)
            .and_then(|bytes| bytes.checked_add(new_bytes))
            .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
                quantity: "analysis allocation replacement",
            })?;
        self.retained_bytes = retained;
        Ok(())
    }

    fn release_to(
        &mut self,
        retained_bytes: usize,
        quantity: &'static str,
    ) -> Result<(), BackendDataflowAnalysisBlocker> {
        if self.retained_bytes < retained_bytes {
            return Err(BackendDataflowAnalysisBlocker::CounterOverflow { quantity });
        }
        self.retained_bytes = retained_bytes;
        Ok(())
    }

    fn check_limit(&self, bytes: usize) -> Result<(), BackendDataflowAnalysisBlocker> {
        if bytes > self.limit_bytes {
            return Err(
                BackendDataflowAnalysisBlocker::RequestedMemoryLimitExceeded {
                    requested_bytes: bytes,
                    limit_bytes: self.limit_bytes,
                },
            );
        }
        Ok(())
    }

    fn record(self, observation: &mut BackendDataflowObservation) {
        observation.retained_capacity_bytes = self.retained_bytes;
        observation.peak_capacity_bytes = self.peak_bytes;
    }
}

/// Exact roots produced for one whole-instruction backend-dataflow site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BackendDataflowSiteRoots {
    statepoint: ExecutionStatepoint,
    roots: Vec<Register>,
}

impl BackendDataflowSiteRoots {
    /// Return the exact semantic statepoint identity.
    pub(super) const fn statepoint(&self) -> &ExecutionStatepoint {
        &self.statepoint
    }

    /// Return canonical X-then-Y roots live before the instruction.
    pub(super) fn roots(&self) -> &[Register] {
        &self.roots
    }
}

/// Typed reason the bounded compiler liveness authority cannot produce roots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum BackendDataflowAnalysisBlocker {
    /// Function semantic analysis retained an unresolved source proof.
    UnresolvedOutcome {
        /// Exact unresolved source proof.
        proof: UnresolvedOutcomeProof,
    },
    /// One instruction's reachability remains proof-dependent.
    ProofDependentInstruction {
        /// Instruction offset within the function being audited.
        source: InstructionOffset,
        /// Exact unresolved source proof.
        proof: UnresolvedOutcomeProof,
    },
    /// A whole-instruction live-in cannot describe an internal subsite.
    InternalSubsiteTimingUnavailable {
        /// Instruction offset within the function being audited.
        source: InstructionOffset,
        /// Unsupported instruction-local subsite.
        subsite: InstructionSubsite,
    },
    /// An action names a source other than its owning compiler node.
    ActionSourceMismatch {
        /// Canonical owning offset.
        expected: InstructionOffset,
        /// Offset claimed by the action.
        actual: InstructionOffset,
        /// Whether the claimed source names the function being audited.
        actual_function_matches: bool,
    },
    /// An action target is outside this function's canonical range.
    ActionTargetOutsideFunction {
        /// Source offset of the action being transferred.
        source: InstructionOffset,
        /// Invalid target offset.
        target: InstructionOffset,
        /// Whether the target names the function being audited.
        target_function_matches: bool,
    },
    /// An action target is not a completely reachable compiler node.
    ActionTargetNotReachable {
        /// Source offset of the action being transferred.
        source: InstructionOffset,
        /// Non-reachable target offset.
        target: InstructionOffset,
    },
    /// An action transfer itself depends on an unresolved proof.
    ProofDependentTransfer {
        /// Source offset of the action being transferred.
        source: InstructionOffset,
        /// Exact unresolved source proof.
        proof: UnresolvedOutcomeProof,
    },
    /// A live Y register cannot be mapped through the selected frame transfer.
    InvalidFrameRegister {
        /// Source offset of the action being transferred.
        source: InstructionOffset,
        /// Target-side live register.
        register: Register,
        /// Compact frame operation that cannot map the register.
        transfer: InvalidFrameTransfer,
    },
    /// A mapped register is absent from the canonical verified vocabulary.
    RegisterMappingUnavailable {
        /// Source offset of the action being transferred.
        source: InstructionOffset,
        /// Target-side live register.
        target_register: Register,
        /// Required source-side register.
        source_register: Register,
    },
    /// Canonical site output does not match the next semantic statepoint.
    CanonicalSiteUnavailable {
        /// Instruction offset of the expected statepoint.
        source: InstructionOffset,
        /// Instruction-local subsite of the expected statepoint.
        subsite: InstructionSubsite,
        /// Canonical output position expected for the statepoint.
        index: usize,
    },
    /// Canonical output retained entries after semantic replay completed.
    UnconsumedCanonicalSites {
        /// Entries consumed by semantic replay.
        consumed: usize,
        /// Entries available from the producer.
        available: usize,
    },
    /// Exact structural counter arithmetic overflowed.
    CounterOverflow {
        /// Quantity whose count overflowed.
        quantity: &'static str,
    },
    /// Requested-memory arithmetic overflowed before allocation.
    RequestedMemoryOverflow {
        /// Memory region whose computation overflowed.
        region: &'static str,
    },
    /// Exact requested analysis memory exceeds the hard bound.
    RequestedMemoryLimitExceeded {
        /// Exact requested bytes.
        requested_bytes: usize,
        /// Configured hard limit.
        limit_bytes: usize,
    },
    /// A bounded allocation could not reserve its checked request.
    AllocationUnavailable {
        /// Memory region that could not be reserved.
        region: &'static str,
        /// Exact requested payload bytes.
        requested_bytes: usize,
    },
    /// Deterministic fixed-point work exceeded the hard bound.
    WorkLimitExceeded {
        /// Work units requested by the next operation.
        requested_units: usize,
        /// Configured hard limit.
        limit_units: usize,
    },
}

/// Compact invalid frame operation retained by a typed blocker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InvalidFrameTransfer {
    /// A Y register crosses a newly opened frame.
    Open {
        /// Opened frame slots.
        slots: u16,
    },
    /// A Y register crosses a closed frame.
    Close {
        /// Closed frame slots.
        slots: u16,
    },
    /// A Y register falls outside or overflows a trim mapping.
    Trim {
        /// Leading logical slots removed.
        words: u16,
        /// Logical slots remaining after the trim.
        remaining: u16,
    },
    /// A target Y register cannot cross an exception-frame restoration.
    Restore {
        /// Exact source and restored frame relation.
        mapping: FrameRestore,
        /// Why the target coordinate cannot be mapped.
        reason: InvalidRestoreCoordinate,
    },
}

/// Exact reason a target Y coordinate cannot cross a restore transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InvalidRestoreCoordinate {
    /// The target names a leading restored slot removed before the edge.
    AbsentFromSource,
    /// The target is outside the restored target frame.
    OutsideRestoredFrame,
}

/// Rejection-only outcome of the shadow backend-dataflow audit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum BackendDataflowAuditFailure {
    /// Compiler liveness could not produce exact roots.
    Analysis(BackendDataflowAnalysisRejection),
    /// Liveness succeeded, but the intentionally incomplete schema rejected.
    IncompleteSchema(StatepointSchemaRejection),
    /// The verifier unexpectedly accepted evidence with every later family absent.
    VerifierAcceptedPartialEvidence,
}

/// Shadow packet that cannot carry a certificate or native admission result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BackendDataflowAuditRejection {
    observation: BackendDataflowObservation,
    sites: Vec<BackendDataflowSiteRoots>,
    failure: BackendDataflowAuditFailure,
}

impl BackendDataflowAuditRejection {
    /// Return exact structural and memory counters from this audit.
    pub(super) const fn observation(&self) -> &BackendDataflowObservation {
        &self.observation
    }

    /// Return roots produced before the mandatory schema rejection.
    pub(super) fn sites(&self) -> &[BackendDataflowSiteRoots] {
        &self.sites
    }

    /// Return the typed reason this packet cannot admit native execution.
    pub(super) const fn failure(&self) -> &BackendDataflowAuditFailure {
        &self.failure
    }
}

/// Bounded analysis rejection retaining one canonical primary blocker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BackendDataflowAnalysisRejection {
    primary: BackendDataflowAnalysisBlocker,
}

impl BackendDataflowAnalysisRejection {
    /// Return the first blocker in canonical scan or execution order.
    pub(super) const fn primary(&self) -> &BackendDataflowAnalysisBlocker {
        &self.primary
    }
}

struct BlockerCollector {
    total: usize,
    primary: Option<BackendDataflowAnalysisBlocker>,
}

impl BlockerCollector {
    fn new() -> Self {
        Self {
            total: 0,
            primary: None,
        }
    }

    fn push(&mut self, blocker: impl FnOnce() -> BackendDataflowAnalysisBlocker) {
        let Some(total) = self.total.checked_add(1) else {
            self.primary = Some(BackendDataflowAnalysisBlocker::CounterOverflow {
                quantity: "analysis blockers",
            });
            return;
        };
        self.total = total;
        if self.primary.is_none() {
            self.primary = Some(blocker());
        }
    }

    fn is_empty(&self) -> bool {
        self.total == 0
    }

    fn finish(
        self,
        observation: &mut BackendDataflowObservation,
    ) -> BackendDataflowAnalysisRejection {
        observation.analysis_blockers = self.total;
        observation.omitted_analysis_blockers = self
            .total
            .checked_sub(1)
            .expect("nonempty blocker collector has one retained primary");
        BackendDataflowAnalysisRejection {
            primary: self
                .primary
                .expect("nonempty blocker collector retains a primary blocker"),
        }
    }
}

/// Audit exact whole-instruction backend-dataflow roots without native wiring.
///
/// This function always returns a rejection packet. Successful liveness is
/// deliberately joined to compiler results whose later evidence fields remain
/// absent, so the static verifier must reject and no certificate can escape.
pub(super) fn audit_backend_dataflow(
    execution: &CompilerExecutionIr,
) -> BackendDataflowAuditRejection {
    audit_backend_dataflow_with_memory_limit(execution, MAX_ANALYSIS_STORAGE_BYTES)
}

fn audit_backend_dataflow_with_memory_limit(
    execution: &CompilerExecutionIr,
    memory_limit_bytes: usize,
) -> BackendDataflowAuditRejection {
    let observation = BackendDataflowObservation::new(execution);
    let memory = AnalysisMemoryLedger::new(observation.observation_owner_bytes, memory_limit_bytes);
    audit_backend_dataflow_with_ledger(execution, observation, memory)
}

fn audit_backend_dataflow_with_ledger(
    execution: &CompilerExecutionIr,
    mut observation: BackendDataflowObservation,
    mut memory: AnalysisMemoryLedger,
) -> BackendDataflowAuditRejection {
    let sites = match analyze_backend_dataflow(execution, &mut observation, &mut memory) {
        Ok(sites) => sites,
        Err(blockers) => {
            memory
                .release_to(
                    observation.observation_owner_bytes,
                    "analysis failure retained storage",
                )
                .expect("analysis failure still retains its observation owner");
            memory.record(&mut observation);
            return BackendDataflowAuditRejection {
                observation,
                sites: Vec::new(),
                failure: BackendDataflowAuditFailure::Analysis(blockers),
            };
        }
    };

    let results = match partial_results(execution, &sites, &mut observation, &mut memory) {
        Ok(results) => results,
        Err(blocker) => {
            observation.analysis_blockers = 1;
            let retained_site_bytes = observation
                .observation_owner_bytes
                .checked_add(observation.output_owner_capacity_bytes)
                .and_then(|bytes| bytes.checked_add(observation.output_root_capacity_bytes))
                .expect("returned site capacity has a checked sum");
            memory
                .release_to(
                    retained_site_bytes,
                    "partial result failure retained storage",
                )
                .expect("partial-result failure retains its returned sites");
            memory.record(&mut observation);
            return BackendDataflowAuditRejection {
                observation,
                sites,
                failure: BackendDataflowAuditFailure::Analysis(BackendDataflowAnalysisRejection {
                    primary: blocker,
                }),
            };
        }
    };
    // The liveness ledger covers the partial compiler evidence passed across
    // this boundary. The schema verifier owns its separately bounded indexes
    // and diagnostic packet; those allocations are not liveness storage.
    let failure = match verify_statepoint_schema(execution, &results) {
        Err(rejection) => BackendDataflowAuditFailure::IncompleteSchema(rejection),
        Ok(_certificate) => BackendDataflowAuditFailure::VerifierAcceptedPartialEvidence,
    };
    drop(results);
    let partial_bytes = observation
        .partial_result_owner_capacity_bytes
        .checked_add(observation.partial_result_payload_capacity_bytes)
        .expect("retained partial result capacity has a checked sum");
    memory
        .release(partial_bytes, "partial result storage release")
        .expect("partial result storage remains charged exactly once");
    memory.record(&mut observation);
    BackendDataflowAuditRejection {
        observation,
        sites,
        failure,
    }
}

fn analyze_backend_dataflow(
    execution: &CompilerExecutionIr,
    observation: &mut BackendDataflowObservation,
    memory: &mut AnalysisMemoryLedger,
) -> Result<Vec<BackendDataflowSiteRoots>, BackendDataflowAnalysisRejection> {
    // Returning from the inner function is the ownership boundary: every
    // fixed analysis Vec has dropped, while `sites` and their root Vecs move
    // into this scope. Only then may their fixed-capacity charge be released.
    let (sites, fixed_capacity_bytes) =
        analyze_backend_dataflow_fixed_phase(execution, observation, memory)?;
    memory
        .release(fixed_capacity_bytes, "fixed analysis storage release")
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    memory.record(observation);
    Ok(sites)
}

fn analyze_backend_dataflow_fixed_phase(
    execution: &CompilerExecutionIr,
    observation: &mut BackendDataflowObservation,
    memory: &mut AnalysisMemoryLedger,
) -> Result<(Vec<BackendDataflowSiteRoots>, usize), BackendDataflowAnalysisRejection> {
    let mut blockers = BlockerCollector::new();

    for proof in execution.unresolved_outcomes() {
        spend_work(observation, 1).map_err(|blocker| singleton_rejection(observation, blocker))?;
        blockers.push(|| BackendDataflowAnalysisBlocker::UnresolvedOutcome {
            proof: proof.clone(),
        });
    }

    for node in execution.instructions() {
        spend_work(observation, 1).map_err(|blocker| singleton_rejection(observation, blocker))?;
        match &node.reachability {
            InstructionReachability::Unreachable => {
                if increment(&mut observation.unreachable_instructions).is_err() {
                    return counter_overflow(observation, "unreachable instructions");
                }
                continue;
            }
            InstructionReachability::ProofDependent { proof } => {
                if increment(&mut observation.proof_dependent_instructions).is_err() {
                    return counter_overflow(observation, "proof-dependent instructions");
                }
                blockers.push(
                    || BackendDataflowAnalysisBlocker::ProofDependentInstruction {
                        source: node.source.offset,
                        proof: proof.clone(),
                    },
                );
                continue;
            }
            InstructionReachability::Reachable(_) => {
                if increment(&mut observation.reachable_instructions).is_err() {
                    return counter_overflow(observation, "reachable instructions");
                }
            }
        }

        spend_work(observation, node.actions().len())
            .map_err(|blocker| singleton_rejection(observation, blocker))?;
        let register_entries = node
            .term_uses()
            .len()
            .checked_add(node.term_definitions().len())
            .and_then(|count| {
                node.actions().iter().try_fold(count, |count, action| {
                    count.checked_add(action.transfer.term_definitions().len())
                })
            });
        let Some(register_entries) = register_entries else {
            return counter_overflow(observation, "register fact entries");
        };
        let Some(next_register_entries) = observation
            .register_fact_entries
            .checked_add(register_entries)
        else {
            return counter_overflow(observation, "register fact entries");
        };
        observation.register_fact_entries = next_register_entries;

        for statepoint in node.statepoints() {
            spend_work(observation, 1)
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
            if !matches!(statepoint.roots, StatepointRoots::BackendDataflow) {
                continue;
            }
            if increment(&mut observation.backend_dataflow_sites).is_err() {
                return counter_overflow(observation, "backend-dataflow sites");
            }
            if statepoint.subsite != InstructionSubsite::Instruction {
                if increment(&mut observation.internal_subsite_requests).is_err() {
                    return counter_overflow(observation, "internal-subsite requests");
                }
                blockers.push(|| {
                    BackendDataflowAnalysisBlocker::InternalSubsiteTimingUnavailable {
                        source: statepoint.source.offset,
                        subsite: statepoint.subsite,
                    }
                });
            }
        }

        for action in node.actions() {
            spend_work(observation, 1)
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
            if increment(&mut observation.cfg_actions).is_err() {
                return counter_overflow(observation, "CFG actions");
            }
            if action.source.source() != node.source {
                blockers.push(|| BackendDataflowAnalysisBlocker::ActionSourceMismatch {
                    expected: node.source.offset,
                    actual: action.source.offset(),
                    actual_function_matches: action.source.function() == execution.source,
                });
            }
            if let Some(target) = action.target {
                match execution.instruction(target.offset()) {
                    None if target.function() != execution.source => {
                        blockers.push(|| {
                            BackendDataflowAnalysisBlocker::ActionTargetOutsideFunction {
                                source: action.source.offset(),
                                target: target.offset(),
                                target_function_matches: false,
                            }
                        });
                    }
                    None => blockers.push(|| {
                        BackendDataflowAnalysisBlocker::ActionTargetOutsideFunction {
                            source: action.source.offset(),
                            target: target.offset(),
                            target_function_matches: true,
                        }
                    }),
                    Some(target_node)
                        if target.function() != execution.source
                            || !matches!(
                                target_node.reachability,
                                InstructionReachability::Reachable(_)
                            ) =>
                    {
                        blockers.push(|| {
                            BackendDataflowAnalysisBlocker::ActionTargetNotReachable {
                                source: action.source.offset(),
                                target: target.offset(),
                            }
                        });
                    }
                    Some(_) => {}
                }
            }
            match &action.transfer.frame {
                FrameTransfer::Preserve => {
                    if increment(&mut observation.preserve_transfers).is_err() {
                        return counter_overflow(observation, "preserve transfers");
                    }
                }
                FrameTransfer::Open { .. } => {
                    if increment(&mut observation.open_transfers).is_err() {
                        return counter_overflow(observation, "open transfers");
                    }
                }
                FrameTransfer::Close { .. } => {
                    if increment(&mut observation.close_transfers).is_err() {
                        return counter_overflow(observation, "close transfers");
                    }
                }
                FrameTransfer::Trim { .. } => {
                    if increment(&mut observation.trim_transfers).is_err() {
                        return counter_overflow(observation, "trim transfers");
                    }
                }
                FrameTransfer::Restore(_) => {
                    if increment(&mut observation.restore_transfers).is_err() {
                        return counter_overflow(observation, "restore transfers");
                    }
                }
                FrameTransfer::ProofDependent { proof } => {
                    if increment(&mut observation.proof_dependent_transfers).is_err() {
                        return counter_overflow(observation, "proof-dependent transfers");
                    }
                    blockers.push(|| BackendDataflowAnalysisBlocker::ProofDependentTransfer {
                        source: action.source.offset(),
                        proof: proof.clone(),
                    });
                }
            }
        }
    }

    if !blockers.is_empty() {
        let blockers = blockers.finish(observation);
        return Err(blockers);
    }

    let raw_register_bytes =
        checked_bytes::<Register>(observation.register_fact_entries, "register fact entries")
            .map_err(|blocker| singleton_rejection(observation, blocker))?;
    memory
        .preflight_add(raw_register_bytes, "register vocabulary")
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    let register_collection_visits = observation
        .canonical_instructions
        .checked_add(observation.cfg_actions)
        .and_then(|visits| visits.checked_add(observation.register_fact_entries))
        .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
            quantity: "register collection visits",
        })
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    spend_work(observation, register_collection_visits)
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    let mut registers = reserved_vec_tracked::<Register>(
        memory,
        observation.register_fact_entries,
        "register vocabulary",
    )
    .map_err(|blocker| singleton_rejection(observation, blocker))?;
    for node in execution
        .instructions()
        .iter()
        .filter(|node| matches!(node.reachability, InstructionReachability::Reachable(_)))
    {
        registers.extend_from_slice(node.term_uses());
        registers.extend_from_slice(node.term_definitions());
        for action in node.actions() {
            registers.extend_from_slice(action.transfer.term_definitions());
        }
    }
    spend_sort_and_dedup_work(observation, registers.len())
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    canonicalize_registers(&mut registers);
    close_vocabulary_under_frame_mappings(execution, &mut registers, observation, memory)
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    observation.register_vocabulary_entries = registers.len();
    observation.register_vocabulary_requested_bytes =
        checked_bytes::<Register>(registers.len(), "register vocabulary payload")
            .map_err(|blocker| singleton_rejection(observation, blocker))?;
    observation.register_vocabulary_capacity_bytes =
        checked_bytes::<Register>(registers.capacity(), "register vocabulary capacity")
            .map_err(|blocker| singleton_rejection(observation, blocker))?;

    let words_per_set = registers
        .len()
        .checked_add(63)
        .ok_or(BackendDataflowAnalysisBlocker::RequestedMemoryOverflow {
            region: "bitset word count",
        })
        .map_err(|blocker| singleton_rejection(observation, blocker))?
        / 64;
    let live_words = observation
        .reachable_instructions
        .checked_mul(words_per_set)
        .ok_or(BackendDataflowAnalysisBlocker::RequestedMemoryOverflow {
            region: "live-in bitset matrix",
        })
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    observation.live_in_bitset_requested_bytes =
        checked_bytes::<u64>(live_words, "live-in bitset matrix")
            .map_err(|blocker| singleton_rejection(observation, blocker))?;
    observation.row_index_requested_bytes =
        checked_bytes::<usize>(execution.instructions().len(), "source-to-row index")
            .and_then(|bytes| {
                checked_bytes::<usize>(observation.reachable_instructions, "row-to-source index")
                    .and_then(|rows| {
                        bytes.checked_add(rows).ok_or(
                            BackendDataflowAnalysisBlocker::RequestedMemoryOverflow {
                                region: "row indexes",
                            },
                        )
                    })
            })
            .map_err(|blocker| singleton_rejection(observation, blocker))?;
    observation.predecessor_owner_requested_bytes =
        checked_bytes::<Vec<usize>>(observation.reachable_instructions, "predecessor owners")
            .map_err(|blocker| singleton_rejection(observation, blocker))?;
    observation.predecessor_count_requested_bytes =
        checked_bytes::<usize>(observation.reachable_instructions, "predecessor counts")
            .map_err(|blocker| singleton_rejection(observation, blocker))?;
    observation.worklist_requested_bytes =
        checked_bytes::<usize>(observation.reachable_instructions, "work stack")
            .and_then(|bytes| {
                checked_bytes::<u8>(observation.reachable_instructions, "work membership").and_then(
                    |membership| {
                        bytes.checked_add(membership).ok_or(
                            BackendDataflowAnalysisBlocker::RequestedMemoryOverflow {
                                region: "worklist",
                            },
                        )
                    },
                )
            })
            .map_err(|blocker| singleton_rejection(observation, blocker))?;
    observation.scratch_requested_bytes = checked_bytes::<u64>(words_per_set, "scratch bitset")
        .map_err(|blocker| singleton_rejection(observation, blocker))?;

    spend_work(observation, observation.canonical_instructions)
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    spend_work(observation, observation.cfg_actions)
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    let mut predecessor_capacity_entries = 0usize;
    for node in execution
        .instructions()
        .iter()
        .filter(|node| matches!(node.reachability, InstructionReachability::Reachable(_)))
    {
        for action in node.actions() {
            if action.target.is_some() {
                predecessor_capacity_entries = predecessor_capacity_entries
                    .checked_add(1)
                    .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
                        quantity: "predecessor capacity entries",
                    })
                    .map_err(|blocker| singleton_rejection(observation, blocker))?;
            }
        }
    }
    observation.predecessor_payload_reservation_bytes =
        checked_bytes::<usize>(predecessor_capacity_entries, "predecessor payload capacity")
            .map_err(|blocker| singleton_rejection(observation, blocker))?;

    let fixed_requested = [
        observation.observation_owner_bytes,
        observation.register_vocabulary_capacity_bytes,
        observation.live_in_bitset_requested_bytes,
        observation.row_index_requested_bytes,
        observation.predecessor_owner_requested_bytes,
        observation.predecessor_count_requested_bytes,
        observation.predecessor_payload_reservation_bytes,
        observation.worklist_requested_bytes,
        observation.scratch_requested_bytes,
    ]
    .into_iter()
    .try_fold(0usize, |total, bytes| {
        total
            .checked_add(bytes)
            .ok_or(BackendDataflowAnalysisBlocker::RequestedMemoryOverflow {
                region: "fixed analysis storage",
            })
    })
    .map_err(|blocker| singleton_rejection(observation, blocker))?;
    let fixed_additional_bytes = fixed_requested
        .checked_sub(memory.retained_bytes)
        .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
            quantity: "fixed analysis storage accounting",
        })
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    memory
        .preflight_add(fixed_additional_bytes, "fixed analysis storage")
        .map_err(|blocker| singleton_rejection(observation, blocker))?;

    spend_work(observation, execution.instructions().len())
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    spend_work(observation, execution.instructions().len())
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    let mut row_by_local = reserved_vec_tracked::<usize>(
        memory,
        execution.instructions().len(),
        "source-to-row index",
    )
    .map_err(|blocker| singleton_rejection(observation, blocker))?;
    row_by_local.resize(execution.instructions().len(), usize::MAX);
    let mut local_by_row = reserved_vec_tracked::<usize>(
        memory,
        observation.reachable_instructions,
        "row-to-source index",
    )
    .map_err(|blocker| singleton_rejection(observation, blocker))?;
    for (local, node) in execution.instructions().iter().enumerate() {
        if matches!(node.reachability, InstructionReachability::Reachable(_)) {
            let row = local_by_row.len();
            row_by_local[local] = row;
            local_by_row.push(local);
        }
    }

    let mut predecessor_counts = reserved_vec_tracked::<usize>(
        memory,
        observation.reachable_instructions,
        "predecessor counts",
    )
    .map_err(|blocker| singleton_rejection(observation, blocker))?;
    spend_work(observation, observation.reachable_instructions)
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    predecessor_counts.resize(observation.reachable_instructions, 0);
    let range = execution.instruction_range();
    spend_work(observation, observation.reachable_instructions)
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    spend_work(observation, observation.cfg_actions)
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    for &local in &local_by_row {
        for action in execution.instructions()[local].actions() {
            let Some(target) = action.target else {
                continue;
            };
            let target_local = target.offset().index() - range.start.index();
            let target_row = row_by_local[target_local];
            predecessor_counts[target_row] = predecessor_counts[target_row]
                .checked_add(1)
                .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
                    quantity: "predecessor entries",
                })
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
        }
    }
    let mut predecessors = reserved_vec_tracked::<Vec<usize>>(
        memory,
        observation.reachable_instructions,
        "predecessor owners",
    )
    .map_err(|blocker| singleton_rejection(observation, blocker))?;
    spend_work(observation, observation.reachable_instructions)
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    for &count in &predecessor_counts {
        predecessors.push(
            reserved_vec_tracked::<usize>(memory, count, "predecessor payload")
                .map_err(|blocker| singleton_rejection(observation, blocker))?,
        );
    }
    spend_work(observation, observation.reachable_instructions)
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    spend_work(observation, observation.cfg_actions)
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    for (source_row, &local) in local_by_row.iter().enumerate() {
        for action in execution.instructions()[local].actions() {
            let Some(target) = action.target else {
                continue;
            };
            let target_local = target.offset().index() - range.start.index();
            let target_row = row_by_local[target_local];
            predecessors[target_row].push(source_row);
        }
    }
    for entries in &mut predecessors {
        spend_sort_and_dedup_work(observation, entries.len())
            .map_err(|blocker| singleton_rejection(observation, blocker))?;
        entries.sort_unstable();
        entries.dedup();
    }
    spend_work(observation, observation.reachable_instructions)
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    let predecessor_entries = predecessors
        .iter()
        .try_fold(0usize, |count, entries| count.checked_add(entries.len()))
        .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
            quantity: "canonical predecessor entries",
        })
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    observation.predecessor_payload_requested_bytes =
        checked_bytes::<usize>(predecessor_entries, "canonical predecessor payload")
            .map_err(|blocker| singleton_rejection(observation, blocker))?;

    let mut live = reserved_vec_tracked::<u64>(memory, live_words, "live-in bitset matrix")
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    spend_work(observation, live_words)
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    live.resize(live_words, 0);
    let mut scratch = reserved_vec_tracked::<u64>(memory, words_per_set, "scratch bitset")
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    spend_work(observation, words_per_set)
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    scratch.resize(words_per_set, 0);
    let mut work =
        reserved_vec_tracked::<usize>(memory, observation.reachable_instructions, "work stack")
            .map_err(|blocker| singleton_rejection(observation, blocker))?;
    let mut queued = reserved_vec_tracked::<u8>(
        memory,
        observation.reachable_instructions,
        "work membership",
    )
    .map_err(|blocker| singleton_rejection(observation, blocker))?;
    spend_work(observation, observation.reachable_instructions)
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    queued.resize(observation.reachable_instructions, 1);
    spend_work(observation, observation.reachable_instructions)
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    work.extend((0..observation.reachable_instructions).rev());

    while let Some(row) = work.pop() {
        queued[row] = 0;
        spend_work(observation, 1).map_err(|blocker| singleton_rejection(observation, blocker))?;
        observation.worklist_pops = observation
            .worklist_pops
            .checked_add(1)
            .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
                quantity: "worklist pops",
            })
            .map_err(|blocker| singleton_rejection(observation, blocker))?;
        spend_work(observation, words_per_set)
            .map_err(|blocker| singleton_rejection(observation, blocker))?;
        scratch.fill(0);
        let node = &execution.instructions()[local_by_row[row]];
        for &register in node.term_uses() {
            spend_work(observation, 1)
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
            observation.term_use_visits = observation
                .term_use_visits
                .checked_add(1)
                .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
                    quantity: "term-use visits",
                })
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
            spend_binary_search_work(observation, registers.len(), 1)
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
            let register_index = register_index(&registers, register)
                .ok_or(BackendDataflowAnalysisBlocker::RegisterMappingUnavailable {
                    source: node.source.offset,
                    target_register: register,
                    source_register: register,
                })
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
            union_bit(&mut scratch, register_index, observation)
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
        }

        for action in node.actions() {
            spend_work(observation, 1)
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
            observation.transfer_evaluations = observation
                .transfer_evaluations
                .checked_add(1)
                .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
                    quantity: "transfer evaluations",
                })
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
            let Some(target) = action.target else {
                continue;
            };
            let target_local = target.offset().index() - range.start.index();
            let target_row = row_by_local[target_local];
            let target_bounds = bitset_row_bounds(target_row, words_per_set, live.len())
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
            let target_live = &live[target_bounds];
            for (index, &register) in registers.iter().enumerate() {
                spend_work(observation, 1)
                    .map_err(|blocker| singleton_rejection(observation, blocker))?;
                if !contains_bit(target_live, index) {
                    continue;
                }
                if transfer_defines(action.transfer.term_definitions(), register, observation)
                    .map_err(|blocker| singleton_rejection(observation, blocker))?
                {
                    continue;
                }
                let source_register = transfer_register(
                    action.source.source(),
                    register,
                    &action.transfer.frame,
                    action.transfer.x_clobber,
                    observation,
                )
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
                let Some(source_register) = source_register else {
                    continue;
                };
                spend_binary_search_work(observation, registers.len(), 1)
                    .map_err(|blocker| singleton_rejection(observation, blocker))?;
                let source_index = register_index(&registers, source_register)
                    .ok_or(BackendDataflowAnalysisBlocker::RegisterMappingUnavailable {
                        source: action.source.offset(),
                        target_register: register,
                        source_register,
                    })
                    .map_err(|blocker| singleton_rejection(observation, blocker))?;
                union_bit(&mut scratch, source_index, observation)
                    .map_err(|blocker| singleton_rejection(observation, blocker))?;
            }
        }

        let row_bounds = bitset_row_bounds(row, words_per_set, live.len())
            .map_err(|blocker| singleton_rejection(observation, blocker))?;
        let current = &live[row_bounds.clone()];
        spend_work(observation, words_per_set)
            .map_err(|blocker| singleton_rejection(observation, blocker))?;
        observation.bitset_word_comparisons = observation
            .bitset_word_comparisons
            .checked_add(words_per_set)
            .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
                quantity: "bitset word comparisons",
            })
            .map_err(|blocker| singleton_rejection(observation, blocker))?;
        if current != scratch {
            spend_work(observation, words_per_set)
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
            live[row_bounds].copy_from_slice(&scratch);
            observation.live_in_changes = observation
                .live_in_changes
                .checked_add(1)
                .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
                    quantity: "live-in changes",
                })
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
            for &predecessor in predecessors[row].iter().rev() {
                spend_work(observation, 1)
                    .map_err(|blocker| singleton_rejection(observation, blocker))?;
                if queued[predecessor] == 0 {
                    queued[predecessor] = 1;
                    work.push(predecessor);
                    observation.predecessor_requeues = observation
                        .predecessor_requeues
                        .checked_add(1)
                        .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
                            quantity: "predecessor requeues",
                        })
                        .map_err(|blocker| singleton_rejection(observation, blocker))?;
                }
            }
        }
    }

    let output_owner_requested_bytes = checked_bytes::<BackendDataflowSiteRoots>(
        observation.backend_dataflow_sites,
        "site-root owners",
    )
    .map_err(|blocker| singleton_rejection(observation, blocker))?;
    let mut sites = reserved_vec_tracked::<BackendDataflowSiteRoots>(
        memory,
        observation.backend_dataflow_sites,
        "site-root owners",
    )
    .map_err(|blocker| singleton_rejection(observation, blocker))?;
    observation.output_owner_requested_bytes = output_owner_requested_bytes;
    observation.output_owner_capacity_bytes = vec_capacity_bytes(&sites, "site-root owners")
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    spend_work(observation, observation.reachable_instructions)
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    for (row, &local) in local_by_row.iter().enumerate() {
        let node = &execution.instructions()[local];
        spend_work(observation, node.statepoints().len())
            .map_err(|blocker| singleton_rejection(observation, blocker))?;
        for statepoint in node
            .statepoints()
            .iter()
            .filter(|statepoint| matches!(statepoint.roots, StatepointRoots::BackendDataflow))
        {
            debug_assert_eq!(statepoint.subsite, InstructionSubsite::Instruction);
            let row_bounds = bitset_row_bounds(row, words_per_set, live.len())
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
            let row_live = &live[row_bounds];
            spend_work(observation, registers.len())
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
            let root_count = registers
                .iter()
                .enumerate()
                .filter(|(index, _)| contains_bit(row_live, *index))
                .count();
            let root_bytes = checked_bytes::<Register>(root_count, "site roots")
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
            observation.roots_emitted = observation
                .roots_emitted
                .checked_add(root_count)
                .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
                    quantity: "roots emitted",
                })
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
            if root_count == 0 {
                observation.empty_root_results = observation
                    .empty_root_results
                    .checked_add(1)
                    .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
                        quantity: "empty root results",
                    })
                    .map_err(|blocker| singleton_rejection(observation, blocker))?;
            }
            let mut roots = reserved_vec_tracked::<Register>(memory, root_count, "site roots")
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
            spend_work(observation, registers.len())
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
            roots.extend(
                registers
                    .iter()
                    .copied()
                    .enumerate()
                    .filter_map(|(index, register)| {
                        contains_bit(row_live, index).then_some(register)
                    }),
            );
            observation.output_root_requested_bytes = observation
                .output_root_requested_bytes
                .checked_add(root_bytes)
                .ok_or(BackendDataflowAnalysisBlocker::RequestedMemoryOverflow {
                    region: "site roots",
                })
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
            observation.output_root_capacity_bytes = observation
                .output_root_capacity_bytes
                .checked_add(
                    vec_capacity_bytes(&roots, "site roots")
                        .map_err(|blocker| singleton_rejection(observation, blocker))?,
                )
                .ok_or(BackendDataflowAnalysisBlocker::RequestedMemoryOverflow {
                    region: "site root capacity",
                })
                .map_err(|blocker| singleton_rejection(observation, blocker))?;
            sites.push(BackendDataflowSiteRoots {
                statepoint: ExecutionStatepoint {
                    source: statepoint.source,
                    subsite: statepoint.subsite,
                    reason: statepoint.reason,
                    roots: StatepointRoots::BackendDataflow,
                },
                roots,
            });
        }
    }

    observation.analysis_phase_capacity_bytes = memory.retained_bytes;
    let returned_capacity_bytes = observation
        .observation_owner_bytes
        .checked_add(observation.output_owner_capacity_bytes)
        .and_then(|bytes| bytes.checked_add(observation.output_root_capacity_bytes))
        .ok_or(BackendDataflowAnalysisBlocker::RequestedMemoryOverflow {
            region: "returned site storage",
        })
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    let fixed_capacity_bytes = memory
        .retained_bytes
        .checked_sub(returned_capacity_bytes)
        .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
            quantity: "fixed analysis storage boundary",
        })
        .map_err(|blocker| singleton_rejection(observation, blocker))?;
    Ok((sites, fixed_capacity_bytes))
}

fn partial_results(
    execution: &CompilerExecutionIr,
    sites: &[BackendDataflowSiteRoots],
    observation: &mut BackendDataflowObservation,
    memory: &mut AnalysisMemoryLedger,
) -> Result<Vec<StatepointCompilerResult>, BackendDataflowAnalysisBlocker> {
    let retained_before_partial_results = memory.retained_bytes;
    let mut statepoint_count = 0usize;
    for node in execution.instructions() {
        spend_work(observation, 1)?;
        if !matches!(node.reachability, InstructionReachability::Reachable(_)) {
            continue;
        }
        spend_work(observation, node.statepoints().len())?;
        statepoint_count = statepoint_count
            .checked_add(node.statepoints().len())
            .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
                quantity: "partial statepoint results",
            })?;
    }
    let owner_bytes = checked_bytes::<StatepointCompilerResult>(
        statepoint_count,
        "partial statepoint result owners",
    )?;
    let mut payload_bytes = 0usize;
    let mut backend_site_index = 0usize;
    for node in execution.instructions() {
        spend_work(observation, 1)?;
        if !matches!(node.reachability, InstructionReachability::Reachable(_)) {
            continue;
        }
        for statepoint in node.statepoints() {
            spend_work(observation, 1)?;
            if let StatepointRoots::Exact(registers) = &statepoint.roots {
                payload_bytes = payload_bytes
                    .checked_add(checked_bytes::<Register>(
                        registers.len(),
                        "partial semantic roots",
                    )?)
                    .ok_or(BackendDataflowAnalysisBlocker::RequestedMemoryOverflow {
                        region: "partial semantic roots",
                    })?;
            }
            if matches!(statepoint.roots, StatepointRoots::BackendDataflow) {
                spend_work(observation, 1)?;
                let roots = next_canonical_site(sites, &mut backend_site_index, statepoint)?;
                payload_bytes = payload_bytes
                    .checked_add(checked_bytes::<Register>(
                        roots.roots.len(),
                        "partial backend roots",
                    )?)
                    .ok_or(BackendDataflowAnalysisBlocker::RequestedMemoryOverflow {
                        region: "partial backend roots",
                    })?;
            }
        }
    }
    require_all_sites_consumed(sites, backend_site_index)?;
    let partial_result_bytes = owner_bytes.checked_add(payload_bytes).ok_or(
        BackendDataflowAnalysisBlocker::RequestedMemoryOverflow {
            region: "partial result storage",
        },
    )?;
    memory.preflight_add(partial_result_bytes, "partial result storage")?;

    let mut results = reserved_vec_tracked::<StatepointCompilerResult>(
        memory,
        statepoint_count,
        "partial statepoint result owners",
    )?;
    observation.partial_result_owner_capacity_bytes =
        vec_capacity_bytes(&results, "partial statepoint result owners")?;
    memory.preflight_add(payload_bytes, "partial result payload")?;
    let mut backend_site_index = 0usize;
    for node in execution.instructions() {
        spend_work(observation, 1)?;
        if !matches!(node.reachability, InstructionReachability::Reachable(_)) {
            continue;
        }
        for statepoint in node.statepoints() {
            spend_work(observation, 1)?;
            let backend_dataflow = if matches!(statepoint.roots, StatepointRoots::BackendDataflow) {
                spend_work(observation, 1)?;
                let site = next_canonical_site(sites, &mut backend_site_index, statepoint)?;
                spend_work(observation, site.roots.len())?;
                Some(CompilerDataflowRootResult {
                    source: statepoint.source,
                    subsite: statepoint.subsite,
                    timing: CompilerDataflowRootTiming::BeforeInstruction,
                    roots: clone_registers_tracked(
                        &site.roots,
                        memory,
                        &mut observation.partial_result_payload_capacity_bytes,
                        "partial backend roots",
                    )?,
                })
            } else {
                None
            };
            if let StatepointRoots::Exact(registers) = &statepoint.roots {
                spend_work(observation, registers.len())?;
            }
            results.push(StatepointCompilerResult {
                statepoint: clone_statepoint_tracked(statepoint, memory, observation)?,
                backend_dataflow,
                additional_term_roots: None,
                storage: None,
                materialize: None,
                synchronization: None,
                reload: None,
                locations: None,
                actions: None,
                effects: None,
                policy: None,
                exception: None,
            });
        }
    }
    require_all_sites_consumed(sites, backend_site_index)?;
    observation.partial_result_owner_requested_bytes = owner_bytes;
    observation.partial_result_payload_requested_bytes = payload_bytes;
    let expected_retained = retained_before_partial_results
        .checked_add(observation.partial_result_owner_capacity_bytes)
        .and_then(|bytes| bytes.checked_add(observation.partial_result_payload_capacity_bytes))
        .ok_or(BackendDataflowAnalysisBlocker::RequestedMemoryOverflow {
            region: "partial result retained storage",
        })?;
    if memory.retained_bytes != expected_retained {
        return Err(BackendDataflowAnalysisBlocker::CounterOverflow {
            quantity: "partial result retained storage",
        });
    }
    observation.partial_phase_capacity_bytes = memory.retained_bytes;
    memory.record(observation);
    Ok(results)
}

fn clone_statepoint_tracked(
    statepoint: &ExecutionStatepoint,
    memory: &mut AnalysisMemoryLedger,
    observation: &mut BackendDataflowObservation,
) -> Result<ExecutionStatepoint, BackendDataflowAnalysisBlocker> {
    let roots = match &statepoint.roots {
        StatepointRoots::BackendDataflow => StatepointRoots::BackendDataflow,
        StatepointRoots::LiveXPrefix(prefix) => StatepointRoots::LiveXPrefix(*prefix),
        StatepointRoots::Exact(registers) => StatepointRoots::Exact(clone_registers_tracked(
            registers,
            memory,
            &mut observation.partial_result_payload_capacity_bytes,
            "partial semantic roots",
        )?),
    };
    Ok(ExecutionStatepoint {
        source: statepoint.source,
        subsite: statepoint.subsite,
        reason: statepoint.reason,
        roots,
    })
}

fn clone_registers_tracked(
    registers: &[Register],
    memory: &mut AnalysisMemoryLedger,
    retained_capacity_bytes: &mut usize,
    region: &'static str,
) -> Result<Vec<Register>, BackendDataflowAnalysisBlocker> {
    let mut cloned = reserved_vec_tracked::<Register>(memory, registers.len(), region)?;
    *retained_capacity_bytes = retained_capacity_bytes
        .checked_add(vec_capacity_bytes(&cloned, region)?)
        .ok_or(BackendDataflowAnalysisBlocker::RequestedMemoryOverflow { region })?;
    cloned.extend_from_slice(registers);
    Ok(cloned)
}

fn next_canonical_site<'a>(
    sites: &'a [BackendDataflowSiteRoots],
    index: &mut usize,
    statepoint: &ExecutionStatepoint,
) -> Result<&'a BackendDataflowSiteRoots, BackendDataflowAnalysisBlocker> {
    let site = sites
        .get(*index)
        .filter(|site| site.statepoint == *statepoint)
        .ok_or(BackendDataflowAnalysisBlocker::CanonicalSiteUnavailable {
            source: statepoint.source.offset,
            subsite: statepoint.subsite,
            index: *index,
        })?;
    *index = index
        .checked_add(1)
        .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
            quantity: "canonical backend-dataflow site index",
        })?;
    Ok(site)
}

fn require_all_sites_consumed(
    sites: &[BackendDataflowSiteRoots],
    consumed: usize,
) -> Result<(), BackendDataflowAnalysisBlocker> {
    if consumed != sites.len() {
        return Err(BackendDataflowAnalysisBlocker::UnconsumedCanonicalSites {
            consumed,
            available: sites.len(),
        });
    }
    Ok(())
}

fn close_vocabulary_under_frame_mappings(
    execution: &CompilerExecutionIr,
    registers: &mut Vec<Register>,
    observation: &mut BackendDataflowObservation,
    memory: &mut AnalysisMemoryLedger,
) -> Result<(), BackendDataflowAnalysisBlocker> {
    loop {
        spend_work(observation, observation.canonical_instructions)?;
        spend_work(observation, observation.cfg_actions)?;
        let mut candidate_count = 0usize;
        for node in execution
            .instructions()
            .iter()
            .filter(|node| matches!(node.reachability, InstructionReachability::Reachable(_)))
        {
            for action in node.actions() {
                if !matches!(
                    &action.transfer.frame,
                    FrameTransfer::Trim { .. } | FrameTransfer::Restore(_)
                ) {
                    continue;
                }
                for register in registers.iter() {
                    spend_work(observation, 1)?;
                    observation.vocabulary_closure_visits = observation
                        .vocabulary_closure_visits
                        .checked_add(1)
                        .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
                            quantity: "vocabulary closure visits",
                        })?;
                    let Register::Y(index) = register else {
                        continue;
                    };
                    if closure_source_y(action.source.offset(), *index, &action.transfer.frame)?
                        .is_some()
                    {
                        candidate_count = candidate_count.checked_add(1).ok_or(
                            BackendDataflowAnalysisBlocker::CounterOverflow {
                                quantity: "frame vocabulary candidates",
                            },
                        )?;
                    }
                }
            }
        }

        let candidate_bytes =
            checked_bytes::<Register>(candidate_count, "frame vocabulary candidates")?;
        memory.preflight_add(candidate_bytes, "frame vocabulary candidates")?;
        let mut candidates =
            reserved_vec_tracked::<Register>(memory, candidate_count, "frame vocabulary closure")?;
        observation.vocabulary_closure_peak_capacity_bytes = observation
            .vocabulary_closure_peak_capacity_bytes
            .max(memory.peak_bytes);
        spend_work(observation, observation.canonical_instructions)?;
        spend_work(observation, observation.cfg_actions)?;
        for node in execution
            .instructions()
            .iter()
            .filter(|node| matches!(node.reachability, InstructionReachability::Reachable(_)))
        {
            for action in node.actions() {
                if !matches!(
                    &action.transfer.frame,
                    FrameTransfer::Trim { .. } | FrameTransfer::Restore(_)
                ) {
                    continue;
                }
                for &register in registers.iter() {
                    spend_work(observation, 1)?;
                    observation.vocabulary_closure_visits = observation
                        .vocabulary_closure_visits
                        .checked_add(1)
                        .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
                            quantity: "vocabulary closure visits",
                        })?;
                    let Register::Y(index) = register else {
                        continue;
                    };
                    if let Some(source_index) =
                        closure_source_y(action.source.offset(), index, &action.transfer.frame)?
                    {
                        candidates.push(Register::Y(source_index));
                    }
                }
            }
        }
        spend_sort_and_dedup_work(observation, candidates.len())?;
        canonicalize_registers(&mut candidates);
        spend_binary_search_work(observation, registers.len(), candidates.len())?;
        spend_work(observation, candidates.len())?;
        candidates.retain(|register| register_index(registers, *register).is_none());
        if candidates.is_empty() {
            let candidate_capacity_bytes =
                vec_capacity_bytes(&candidates, "frame vocabulary candidates")?;
            drop(candidates);
            memory.release(
                candidate_capacity_bytes,
                "frame vocabulary candidate release",
            )?;
            return Ok(());
        }

        let next_len = registers.len().checked_add(candidates.len()).ok_or(
            BackendDataflowAnalysisBlocker::CounterOverflow {
                quantity: "frame-closed register vocabulary",
            },
        )?;
        let next_bytes = checked_bytes::<Register>(next_len, "frame-closed vocabulary")?;
        let requested_bytes = next_bytes;
        let old_register_bytes = vec_capacity_bytes(registers, "register vocabulary capacity")?;
        if next_len > registers.capacity() {
            memory.preflight_add(requested_bytes, "frame-closed vocabulary")?;
            registers.try_reserve_exact(candidates.len()).map_err(|_| {
                BackendDataflowAnalysisBlocker::AllocationUnavailable {
                    region: "frame-closed vocabulary",
                    requested_bytes,
                }
            })?;
            let new_register_bytes = vec_capacity_bytes(registers, "register vocabulary capacity")?;
            memory.replace_after_reallocation(
                old_register_bytes,
                new_register_bytes,
                "frame-closed vocabulary",
            )?;
        }
        observation.vocabulary_closure_peak_capacity_bytes = observation
            .vocabulary_closure_peak_capacity_bytes
            .max(memory.peak_bytes);
        let added = candidates.len();
        let candidate_capacity_bytes =
            vec_capacity_bytes(&candidates, "frame vocabulary candidates")?;
        spend_work(observation, added)?;
        registers.extend(candidates);
        spend_sort_and_dedup_work(observation, registers.len())?;
        canonicalize_registers(registers);
        memory.release(
            candidate_capacity_bytes,
            "frame vocabulary candidate release",
        )?;
        debug_assert_eq!(registers.len(), next_len);
        observation.vocabulary_closure_entries = observation
            .vocabulary_closure_entries
            .checked_add(added)
            .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
                quantity: "vocabulary closure entries",
            })?;
        observation.vocabulary_closure_rounds = observation
            .vocabulary_closure_rounds
            .checked_add(1)
            .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
                quantity: "vocabulary closure rounds",
            })?;
    }
}

fn closure_source_y(
    source: InstructionOffset,
    target: u16,
    transfer: &FrameTransfer,
) -> Result<Option<u16>, BackendDataflowAnalysisBlocker> {
    match transfer {
        FrameTransfer::Trim { words, remaining } if target < *remaining => target
            .checked_add(*words)
            .map(Some)
            .ok_or(BackendDataflowAnalysisBlocker::InvalidFrameRegister {
                source,
                register: Register::Y(target),
                transfer: InvalidFrameTransfer::Trim {
                    words: *words,
                    remaining: *remaining,
                },
            }),
        FrameTransfer::Restore(mapping) => Ok(mapping.source_y(target)),
        FrameTransfer::Preserve
        | FrameTransfer::Open { .. }
        | FrameTransfer::Close { .. }
        | FrameTransfer::Trim { .. }
        | FrameTransfer::ProofDependent { .. } => Ok(None),
    }
}

fn transfer_defines(
    definitions: &[Register],
    register: Register,
    observation: &mut BackendDataflowObservation,
) -> Result<bool, BackendDataflowAnalysisBlocker> {
    for &definition in definitions {
        spend_work(observation, 1)?;
        observation.term_definition_visits = observation
            .term_definition_visits
            .checked_add(1)
            .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
                quantity: "term-definition visits",
            })?;
        if definition == register {
            return Ok(true);
        }
    }
    Ok(false)
}

fn unsupported_statepoint_timing(
    statepoint: &ExecutionStatepoint,
) -> Option<BackendDataflowAnalysisBlocker> {
    (statepoint.subsite != InstructionSubsite::Instruction).then_some({
        BackendDataflowAnalysisBlocker::InternalSubsiteTimingUnavailable {
            source: statepoint.source.offset,
            subsite: statepoint.subsite,
        }
    })
}

fn transfer_register(
    source: InstructionSource,
    register: Register,
    frame: &FrameTransfer,
    x_clobber: XRegisterClobber,
    observation: &mut BackendDataflowObservation,
) -> Result<Option<Register>, BackendDataflowAnalysisBlocker> {
    match register {
        Register::X(index) => {
            spend_work(observation, 1)?;
            observation.x_clobber_visits = observation.x_clobber_visits.checked_add(1).ok_or(
                BackendDataflowAnalysisBlocker::CounterOverflow {
                    quantity: "X clobber visits",
                },
            )?;
            Ok(match x_clobber {
                XRegisterClobber::Preserve => Some(register),
                XRegisterClobber::From(first) if u32::from(index) < first => Some(register),
                XRegisterClobber::From(_) => None,
            })
        }
        Register::Y(index) => {
            spend_work(observation, 1)?;
            observation.frame_remap_visits = observation.frame_remap_visits.checked_add(1).ok_or(
                BackendDataflowAnalysisBlocker::CounterOverflow {
                    quantity: "frame remap visits",
                },
            )?;
            match frame {
                FrameTransfer::Preserve => Ok(Some(register)),
                FrameTransfer::Open { .. } | FrameTransfer::Close { .. } => {
                    Err(BackendDataflowAnalysisBlocker::InvalidFrameRegister {
                        source: source.offset,
                        register,
                        transfer: match frame {
                            FrameTransfer::Open { slots } => {
                                InvalidFrameTransfer::Open { slots: *slots }
                            }
                            FrameTransfer::Close { slots } => {
                                InvalidFrameTransfer::Close { slots: *slots }
                            }
                            _ => unreachable!("matched open or close frame transfer"),
                        },
                    })
                }
                FrameTransfer::Trim { words, remaining } if index < *remaining => {
                    let source_index = index.checked_add(*words).ok_or(
                        BackendDataflowAnalysisBlocker::InvalidFrameRegister {
                            source: source.offset,
                            register,
                            transfer: InvalidFrameTransfer::Trim {
                                words: *words,
                                remaining: *remaining,
                            },
                        },
                    )?;
                    Ok(Some(Register::Y(source_index)))
                }
                FrameTransfer::Trim { .. } => {
                    let FrameTransfer::Trim { words, remaining } = frame else {
                        unreachable!("matched trim frame transfer");
                    };
                    Err(BackendDataflowAnalysisBlocker::InvalidFrameRegister {
                        source: source.offset,
                        register,
                        transfer: InvalidFrameTransfer::Trim {
                            words: *words,
                            remaining: *remaining,
                        },
                    })
                }
                FrameTransfer::Restore(mapping) => mapping
                    .source_y(index)
                    .map(Register::Y)
                    .map(Some)
                    .ok_or_else(|| BackendDataflowAnalysisBlocker::InvalidFrameRegister {
                        source: source.offset,
                        register,
                        transfer: InvalidFrameTransfer::Restore {
                            mapping: *mapping,
                            reason: if index >= mapping.restored_slots() {
                                InvalidRestoreCoordinate::OutsideRestoredFrame
                            } else {
                                InvalidRestoreCoordinate::AbsentFromSource
                            },
                        },
                    }),
                FrameTransfer::ProofDependent { proof } => {
                    Err(BackendDataflowAnalysisBlocker::ProofDependentTransfer {
                        source: source.offset,
                        proof: proof.clone(),
                    })
                }
            }
        }
    }
}

fn register_key(register: Register) -> (u8, u16) {
    match register {
        Register::X(index) => (0, index),
        Register::Y(index) => (1, index),
    }
}

fn canonicalize_registers(registers: &mut Vec<Register>) {
    // `register_key` is injective, so equal sort keys are identical values.
    // Unstable ordering therefore cannot affect the canonical deduplicated
    // X-then-Y sequence, and unlike stable slice sorting it allocates no
    // scratch buffer.
    registers.sort_unstable_by_key(|register| register_key(*register));
    registers.dedup();
}

fn register_index(registers: &[Register], register: Register) -> Option<usize> {
    let key = register_key(register);
    registers
        .binary_search_by_key(&key, |register| register_key(*register))
        .ok()
}

fn contains_bit(bits: &[u64], index: usize) -> bool {
    bits.get(index / 64)
        .is_some_and(|word| (*word & (1u64 << (index % 64))) != 0)
}

fn bitset_row_bounds(
    row: usize,
    words_per_set: usize,
    matrix_words: usize,
) -> Result<std::ops::Range<usize>, BackendDataflowAnalysisBlocker> {
    let start = row.checked_mul(words_per_set).ok_or(
        BackendDataflowAnalysisBlocker::RequestedMemoryOverflow {
            region: "bitset row offset",
        },
    )?;
    let end = start.checked_add(words_per_set).ok_or(
        BackendDataflowAnalysisBlocker::RequestedMemoryOverflow {
            region: "bitset row extent",
        },
    )?;
    if end > matrix_words {
        return Err(BackendDataflowAnalysisBlocker::CounterOverflow {
            quantity: "bitset row bounds",
        });
    }
    Ok(start..end)
}

fn union_bit(
    bits: &mut [u64],
    index: usize,
    observation: &mut BackendDataflowObservation,
) -> Result<(), BackendDataflowAnalysisBlocker> {
    spend_work(observation, 1)?;
    observation.bitset_word_unions = observation.bitset_word_unions.checked_add(1).ok_or(
        BackendDataflowAnalysisBlocker::CounterOverflow {
            quantity: "bitset word unions",
        },
    )?;
    let word = bits
        .get_mut(index / 64)
        .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
            quantity: "bitset register index",
        })?;
    *word |= 1u64 << (index % 64);
    Ok(())
}

fn spend_work(
    observation: &mut BackendDataflowObservation,
    units: usize,
) -> Result<(), BackendDataflowAnalysisBlocker> {
    let requested_units = observation.work_units.checked_add(units).ok_or(
        BackendDataflowAnalysisBlocker::CounterOverflow {
            quantity: "analysis work units",
        },
    )?;
    if requested_units > MAX_ANALYSIS_WORK_UNITS {
        return Err(BackendDataflowAnalysisBlocker::WorkLimitExceeded {
            requested_units,
            limit_units: MAX_ANALYSIS_WORK_UNITS,
        });
    }
    observation.work_units = requested_units;
    Ok(())
}

fn spend_sort_and_dedup_work(
    observation: &mut BackendDataflowObservation,
    entries: usize,
) -> Result<(), BackendDataflowAnalysisBlocker> {
    let sort_levels = if entries > 1 {
        (usize::BITS - (entries - 1).leading_zeros()) as usize
    } else {
        0
    };
    let sort_units = entries.checked_mul(sort_levels).ok_or(
        BackendDataflowAnalysisBlocker::CounterOverflow {
            quantity: "sort work units",
        },
    )?;
    let units =
        sort_units
            .checked_add(entries)
            .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
                quantity: "sort and dedup work units",
            })?;
    spend_work(observation, units)
}

fn spend_binary_search_work(
    observation: &mut BackendDataflowObservation,
    entries: usize,
    searches: usize,
) -> Result<(), BackendDataflowAnalysisBlocker> {
    let levels = if entries == 0 {
        0
    } else {
        (usize::BITS - entries.leading_zeros()) as usize
    };
    let units =
        searches
            .checked_mul(levels)
            .ok_or(BackendDataflowAnalysisBlocker::CounterOverflow {
                quantity: "register lookup work units",
            })?;
    spend_work(observation, units)
}

fn increment(value: &mut usize) -> Result<(), ()> {
    *value = value.checked_add(1).ok_or(())?;
    Ok(())
}

fn checked_bytes<T>(
    count: usize,
    region: &'static str,
) -> Result<usize, BackendDataflowAnalysisBlocker> {
    count
        .checked_mul(size_of::<T>())
        .ok_or(BackendDataflowAnalysisBlocker::RequestedMemoryOverflow { region })
}

fn check_memory_limit(bytes: usize) -> Result<(), BackendDataflowAnalysisBlocker> {
    if bytes > MAX_ANALYSIS_STORAGE_BYTES {
        return Err(
            BackendDataflowAnalysisBlocker::RequestedMemoryLimitExceeded {
                requested_bytes: bytes,
                limit_bytes: MAX_ANALYSIS_STORAGE_BYTES,
            },
        );
    }
    Ok(())
}

fn vec_capacity_bytes<T>(
    values: &Vec<T>,
    region: &'static str,
) -> Result<usize, BackendDataflowAnalysisBlocker> {
    checked_bytes::<T>(values.capacity(), region)
}

fn reserved_vec<T>(
    count: usize,
    region: &'static str,
) -> Result<Vec<T>, BackendDataflowAnalysisBlocker> {
    let requested_bytes = checked_bytes::<T>(count, region)?;
    let mut values = Vec::new();
    values.try_reserve_exact(count).map_err(|_| {
        BackendDataflowAnalysisBlocker::AllocationUnavailable {
            region,
            requested_bytes,
        }
    })?;
    Ok(values)
}

fn reserved_vec_tracked<T>(
    memory: &mut AnalysisMemoryLedger,
    count: usize,
    region: &'static str,
) -> Result<Vec<T>, BackendDataflowAnalysisBlocker> {
    let requested_bytes = checked_bytes::<T>(count, region)?;
    memory.preflight_add(requested_bytes, region)?;
    #[cfg(test)]
    if memory.should_fail_reservation(region, requested_bytes) {
        return Err(BackendDataflowAnalysisBlocker::AllocationUnavailable {
            region,
            requested_bytes,
        });
    }
    let values = reserved_vec(count, region)?;
    memory.retain_after_reservation(vec_capacity_bytes(&values, region)?, region)?;
    Ok(values)
}

fn counter_overflow<T>(
    observation: &mut BackendDataflowObservation,
    quantity: &'static str,
) -> Result<T, BackendDataflowAnalysisRejection> {
    observation.analysis_blockers = 1;
    observation.omitted_analysis_blockers = 0;
    Err(BackendDataflowAnalysisRejection {
        primary: BackendDataflowAnalysisBlocker::CounterOverflow { quantity },
    })
}

fn singleton_rejection(
    observation: &mut BackendDataflowObservation,
    blocker: BackendDataflowAnalysisBlocker,
) -> BackendDataflowAnalysisRejection {
    observation.analysis_blockers = 1;
    observation.omitted_analysis_blockers = 0;
    BackendDataflowAnalysisRejection { primary: blocker }
}

#[cfg(test)]
mod tests {
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::{
        DreamModule, FrameTransfer, FunctionIr, Instruction, InstructionSubsite, Label,
        LabelOffsets, PortableModuleAtomImage, StatepointReason, lower,
    };
    use dreamvm_loader::parse_beam;
    use erly_symbols::Atom;

    use super::super::StatepointSchemaBlocker;
    use super::*;

    fn fixture_execution(fixture: &str, function_name: &str, arity: u32) -> CompilerExecutionIr {
        let bifs = BifTable::new();
        let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
            .expect("parse committed fixture BEAM");
        let module = lower(&repr, &bifs).expect("lower committed fixture BEAM");
        execution_for(&module, function_name, arity)
    }

    fn execution_for(module: &DreamModule, function_name: &str, arity: u32) -> CompilerExecutionIr {
        let function = module
            .functions
            .iter()
            .find(|function| {
                module
                    .atom(function.name)
                    .is_some_and(|name| name.as_str() == function_name)
                    && function.arity == arity
            })
            .expect("fixture function exists");
        module
            .analyze_function(function)
            .expect("fixture function analyzes")
            .compiler_execution_ir()
    }

    fn nested_restore_execution() -> CompilerExecutionIr {
        let module_atom = Atom::from_utf8(b"restore_shape").unwrap();
        let function_atom = Atom::from_utf8(b"run").unwrap();
        let atom_image =
            PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
                .expect("unique constructed atom image");
        let name = atom_image
            .locus_of(&module_atom)
            .expect("module atom belongs to its image");
        let function_name = atom_image
            .locus_of(&function_atom)
            .expect("function atom belongs to its image");
        let instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::Allocate {
                stack_need: 5,
                live: 0,
            },
            Instruction::Try {
                y: 4,
                fail: Label(3),
            },
            Instruction::Trim {
                words: 1,
                remaining: 4,
            },
            Instruction::Try {
                y: 2,
                fail: Label(2),
            },
            Instruction::Trim {
                words: 1,
                remaining: 3,
            },
            Instruction::Trim {
                words: 1,
                remaining: 2,
            },
            Instruction::Badmatch {
                src: dreamvm_ir::Operand::Register(Register::X(0)),
            },
            Instruction::Label { n: 2 },
            Instruction::TryCase { y: 2 },
            Instruction::Badmatch {
                src: dreamvm_ir::Operand::Register(Register::X(0)),
            },
            Instruction::Label { n: 3 },
            Instruction::TryCase { y: 4 },
            Instruction::Deallocate { n: 5 },
            Instruction::Return,
        ];
        let mut labels = LabelOffsets::new();
        labels.insert(Label(1), 0);
        labels.insert(Label(2), 8);
        labels.insert(Label(3), 11);
        let module = DreamModule::with_defaults(
            atom_image,
            name,
            vec![FunctionIr {
                name: function_name,
                arity: 0,
                entry: Label(1),
            }],
            instructions,
            labels,
        );
        execution_for(&module, "run", 0)
    }

    fn incomplete_schema(audit: &BackendDataflowAuditRejection) -> &StatepointSchemaRejection {
        match audit.failure() {
            BackendDataflowAuditFailure::IncompleteSchema(rejection) => rejection,
            failure => panic!("liveness must reach the fail-closed schema: {failure:?}"),
        }
    }

    fn site_with_reason(
        audit: &BackendDataflowAuditRejection,
        reason: StatepointReason,
    ) -> &BackendDataflowSiteRoots {
        audit
            .sites()
            .iter()
            .find(|site| site.statepoint().reason == reason)
            .expect("fixture statepoint reason")
    }

    #[test]
    fn real_send_roots_are_exact_before_commit_and_schema_stays_closed() {
        let execution = fixture_execution("trace_events", "send_msg", 2);
        let audit = audit_backend_dataflow(&execution);
        let rejection = incomplete_schema(&audit);
        let send = site_with_reason(&audit, StatepointReason::SendCommit);

        assert_eq!(
            send.roots(),
            &[Register::X(0), Register::X(1), Register::Y(0)]
        );
        assert_eq!(send.statepoint().subsite, InstructionSubsite::Instruction);
        assert!(
            !rejection.blockers().iter().any(|blocker| matches!(
                blocker,
                StatepointSchemaBlocker::BackendDataflowUnresolved { .. }
            )),
            "the real producer must discharge backend dataflow"
        );
        assert!(rejection.blockers().iter().any(|blocker| matches!(
            blocker,
            StatepointSchemaBlocker::MissingAdditionalTermRootResult { .. }
        )));
        assert!(rejection.blockers().iter().any(|blocker| matches!(
            blocker,
            StatepointSchemaBlocker::MissingStorageLayout { .. }
        )));

        let observation = audit.observation();
        assert_eq!(observation.backend_dataflow_sites, 1);
        assert_eq!(observation.roots_emitted, 3);
        assert!(observation.register_vocabulary_entries < 8);
        assert!(observation.peak_capacity_bytes <= MAX_ANALYSIS_STORAGE_BYTES);
        assert!(observation.peak_capacity_bytes >= observation.retained_capacity_bytes);
        assert!(
            observation.peak_capacity_bytes >= observation.vocabulary_closure_peak_capacity_bytes
        );
        assert_eq!(
            observation.retained_capacity_bytes,
            observation.observation_owner_bytes
                + observation.output_owner_capacity_bytes
                + observation.output_root_capacity_bytes,
            "final retained storage is exactly the observation and returned sites"
        );
        assert!(observation.live_in_bitset_requested_bytes > 0);
        assert_eq!(
            observation.predecessor_count_requested_bytes,
            observation.reachable_instructions * size_of::<usize>()
        );
        assert!(
            observation.predecessor_payload_requested_bytes
                <= observation.predecessor_payload_reservation_bytes
        );
        assert!(observation.partial_result_owner_requested_bytes > 0);
        assert!(observation.partial_result_payload_requested_bytes > 0);
    }

    #[test]
    fn exact_peak_budget_separates_analysis_and_partial_result_lifetimes() {
        let execution = fixture_execution("trace_events", "send_msg", 2);
        let baseline = audit_backend_dataflow(&execution);
        incomplete_schema(&baseline);
        let baseline_observation = baseline.observation();
        let exact_peak = baseline_observation.peak_capacity_bytes;
        let formerly_double_charged = baseline_observation
            .analysis_phase_capacity_bytes
            .checked_add(baseline_observation.partial_result_owner_capacity_bytes)
            .and_then(|bytes| {
                bytes.checked_add(baseline_observation.partial_result_payload_capacity_bytes)
            })
            .expect("fixture accounting sum");

        assert!(
            formerly_double_charged > exact_peak,
            "the regression fixture must distinguish sequential phase storage"
        );
        let exact = audit_backend_dataflow_with_memory_limit(&execution, exact_peak);
        incomplete_schema(&exact);
        assert_eq!(exact.observation().peak_capacity_bytes, exact_peak);

        let below_peak = audit_backend_dataflow_with_memory_limit(&execution, exact_peak - 1);
        let BackendDataflowAuditFailure::Analysis(rejection) = below_peak.failure() else {
            panic!("a genuinely excessive simultaneous peak must fail closed");
        };
        let BackendDataflowAnalysisBlocker::RequestedMemoryLimitExceeded {
            requested_bytes,
            limit_bytes,
        } = rejection.primary()
        else {
            panic!("below-peak audit must report its exact memory request");
        };
        assert!(*requested_bytes > *limit_bytes && *limit_bytes == exact_peak - 1);
        assert_eq!(
            below_peak.observation().retained_capacity_bytes,
            below_peak.observation().observation_owner_bytes
                + below_peak.observation().output_owner_capacity_bytes
                + below_peak.observation().output_root_capacity_bytes,
            "failure observations must not retain dropped phase storage"
        );
    }

    #[test]
    fn partial_root_clone_failure_retains_only_completed_site_output() {
        let execution = fixture_execution("bif_reduction_cost", "reds", 1);
        let baseline = audit_backend_dataflow(&execution);
        incomplete_schema(&baseline);
        assert!(
            baseline
                .sites()
                .iter()
                .filter(|site| !site.roots().is_empty())
                .count()
                >= 2,
            "the fixture must reach more than one non-empty partial root clone"
        );

        let observation = BackendDataflowObservation::new(&execution);
        let mut memory = AnalysisMemoryLedger::new(
            observation.observation_owner_bytes,
            MAX_ANALYSIS_STORAGE_BYTES,
        );
        memory.inject_reservation_failure("partial backend roots", 1);
        let rejected = audit_backend_dataflow_with_ledger(&execution, observation, memory);

        let BackendDataflowAuditFailure::Analysis(rejection) = rejected.failure() else {
            panic!("the injected partial clone failure must reject analysis");
        };
        assert!(matches!(
            rejection.primary(),
            BackendDataflowAnalysisBlocker::AllocationUnavailable {
                region: "partial backend roots",
                requested_bytes,
            } if *requested_bytes > 0
        ));
        assert_eq!(
            rejected.sites(),
            baseline.sites(),
            "a partial-result failure must return every completed backend site"
        );

        let observation = rejected.observation();
        let returned_site_bytes = observation
            .observation_owner_bytes
            .checked_add(observation.output_owner_capacity_bytes)
            .and_then(|bytes| bytes.checked_add(observation.output_root_capacity_bytes))
            .expect("returned site capacity sum");
        let abandoned_partial_bytes = observation
            .partial_result_owner_capacity_bytes
            .checked_add(observation.partial_result_payload_capacity_bytes)
            .expect("partial allocation capacity sum");
        assert!(observation.partial_result_owner_capacity_bytes > 0);
        assert!(observation.partial_result_payload_capacity_bytes > 0);
        assert_eq!(observation.partial_phase_capacity_bytes, 0);
        assert_eq!(observation.retained_capacity_bytes, returned_site_bytes);
        assert!(
            observation.peak_capacity_bytes
                >= returned_site_bytes
                    .checked_add(abandoned_partial_bytes)
                    .expect("partial clone peak sum")
        );
        assert!(observation.peak_capacity_bytes >= observation.analysis_phase_capacity_bytes);
    }

    #[test]
    fn divergent_mailbox_outcomes_apply_definitions_and_clobbers_exactly() {
        let execution = fixture_execution("trace_events", "recv_one", 0);
        let first = audit_backend_dataflow(&execution);
        let second = audit_backend_dataflow(&execution);
        incomplete_schema(&first);

        assert_eq!(
            first, second,
            "canonical work order and counters must repeat"
        );
        let root_sets = first
            .sites()
            .iter()
            .filter(|site| site.statepoint().reason == StatepointReason::MailboxCommit)
            .map(|site| site.roots())
            .collect::<Vec<_>>();
        assert_eq!(root_sets, vec![&[Register::X(0)][..], &[][..]]);
        assert!(first.observation().cfg_actions > first.sites().len());
        assert!(first.observation().transfer_evaluations > 0);
        assert!(first.observation().term_definition_visits > 0);
        assert!(first.observation().x_clobber_visits > 0);
    }

    #[test]
    fn receive_cycle_reaches_a_deterministic_fixed_point() {
        let execution = fixture_execution("wait_timeout_test", "block", 0);
        let audit = audit_backend_dataflow(&execution);
        incomplete_schema(&audit);

        assert!(audit.observation().predecessor_requeues > 0);
        assert!(audit.observation().worklist_pops > audit.observation().reachable_instructions);
        assert!(audit.observation().live_in_changes > 0);
        assert!(audit.observation().work_units <= MAX_ANALYSIS_WORK_UNITS);
    }

    #[test]
    fn real_trimmed_function_covers_every_resolvable_frame_transfer() {
        let execution = fixture_execution("bif_reduction_cost", "reds", 1);
        let audit = audit_backend_dataflow(&execution);
        incomplete_schema(&audit);
        let observation = audit.observation();

        assert!(observation.preserve_transfers > 0);
        assert!(observation.open_transfers > 0);
        assert!(observation.close_transfers > 0);
        assert_eq!(observation.trim_transfers, 2);
        assert_eq!(observation.restore_transfers, 0);
        assert_eq!(observation.proof_dependent_transfers, 0);
        assert!(observation.frame_remap_visits > 0);
    }

    #[test]
    fn real_restore_maps_exact_roots_and_reaches_the_closed_schema() {
        let execution = fixture_execution("bif_reduction_cost", "binary_to_list_catch", 1);
        let audit = audit_backend_dataflow(&execution);
        incomplete_schema(&audit);
        let site = site_with_reason(&audit, StatepointReason::Call);

        assert_eq!(site.roots(), &[Register::X(0)]);
        assert!(audit.observation().restore_transfers > 0);
        assert!(audit.observation().backend_dataflow_sites > 0);
        assert!(!audit.sites().is_empty());
    }

    #[test]
    fn unresolved_and_proof_dependent_execution_fails_before_allocation() {
        let execution = fixture_execution("otp/application_controller", "-load/2-fun-0-", 2);
        let audit = audit_backend_dataflow(&execution);

        let BackendDataflowAuditFailure::Analysis(rejection) = audit.failure() else {
            panic!("unresolved atomic tail transfer must block liveness");
        };
        assert!(matches!(
            rejection.primary(),
            BackendDataflowAnalysisBlocker::UnresolvedOutcome { .. }
        ));
        assert!(audit.observation().proof_dependent_instructions > 0);
        assert!(audit.observation().analysis_blockers > 1);
        assert!(audit.observation().omitted_analysis_blockers > 0);
        assert!(audit.sites().is_empty());
        assert_eq!(audit.observation().live_in_bitset_requested_bytes, 0);
        assert_eq!(
            audit.observation().retained_capacity_bytes,
            audit.observation().observation_owner_bytes,
            "failed analysis must not claim temporary storage after it drops"
        );

        let proof = execution.unresolved_outcomes()[0].clone();
        let source = execution.instructions()[0].source;
        let mut observation = BackendDataflowObservation::new(&execution);
        assert!(matches!(
            transfer_register(
                source,
                Register::Y(0),
                &FrameTransfer::ProofDependent { proof },
                XRegisterClobber::Preserve,
                &mut observation,
            ),
            Err(BackendDataflowAnalysisBlocker::ProofDependentTransfer { .. })
        ));
    }

    #[test]
    fn internal_subsite_never_borrows_whole_instruction_liveness() {
        let execution = fixture_execution("trace_events", "send_msg", 2);
        let mut statepoint = execution
            .statepoints()
            .find(|statepoint| matches!(statepoint.roots, StatepointRoots::BackendDataflow))
            .expect("send statepoint")
            .clone();
        statepoint.subsite = InstructionSubsite::BsMatchCommand(0);

        assert!(matches!(
            unsupported_statepoint_timing(&statepoint),
            Some(BackendDataflowAnalysisBlocker::InternalSubsiteTimingUnavailable {
                source,
                subsite
            }) if source == statepoint.source.offset && subsite == statepoint.subsite
        ));
    }

    #[test]
    fn sparse_vocabulary_and_memory_bounds_do_not_follow_largest_index() {
        let mut registers = vec![
            Register::Y(u16::MAX),
            Register::X(u16::MAX),
            Register::X(0),
            Register::Y(7),
            Register::X(u16::MAX),
        ];
        canonicalize_registers(&mut registers);

        assert_eq!(
            registers,
            vec![
                Register::X(0),
                Register::X(u16::MAX),
                Register::Y(7),
                Register::Y(u16::MAX)
            ]
        );
        assert_eq!(registers.len().div_ceil(64), 1);
        assert!(matches!(
            check_memory_limit(MAX_ANALYSIS_STORAGE_BYTES + 1),
            Err(BackendDataflowAnalysisBlocker::RequestedMemoryLimitExceeded {
                requested_bytes,
                limit_bytes: MAX_ANALYSIS_STORAGE_BYTES
            }) if requested_bytes == MAX_ANALYSIS_STORAGE_BYTES + 1
        ));
    }

    #[test]
    fn frame_extension_peak_counts_only_a_successful_reallocation() {
        let owner_bytes = 512;
        let register_bytes = size_of::<Register>();
        let old_bytes = 8 * register_bytes;
        let candidate_bytes = 2 * register_bytes;
        let new_bytes = 11 * register_bytes;
        let mut memory = AnalysisMemoryLedger::new(owner_bytes, usize::MAX);
        memory
            .retain_after_reservation(old_bytes, "test register vocabulary")
            .expect("old register allocation fits");
        memory
            .retain_after_reservation(candidate_bytes, "test frame candidates")
            .expect("candidate allocation fits");

        memory
            .replace_after_reallocation(old_bytes, old_bytes, "spare register capacity")
            .expect("unchanged capacity needs no replacement allocation");
        assert_eq!(memory.peak_bytes, owner_bytes + old_bytes + candidate_bytes);

        memory
            .replace_after_reallocation(old_bytes, new_bytes, "grown register capacity")
            .expect("successful replacement fits");
        assert_eq!(
            memory.peak_bytes,
            owner_bytes + old_bytes + candidate_bytes + new_bytes
        );
        assert_eq!(
            memory.retained_bytes,
            owner_bytes + candidate_bytes + new_bytes
        );

        let actual_peak = owner_bytes + old_bytes + candidate_bytes + new_bytes;
        let mut rejected = AnalysisMemoryLedger::new(owner_bytes, actual_peak - 1);
        rejected
            .retain_after_reservation(old_bytes, "test register vocabulary")
            .expect("old register allocation fits below replacement peak");
        rejected
            .retain_after_reservation(candidate_bytes, "test frame candidates")
            .expect("candidate allocation fits below replacement peak");
        assert!(
            rejected
                .replace_after_reallocation(old_bytes, new_bytes, "grown register capacity")
                .is_err()
        );
        assert_eq!(
            rejected.retained_bytes,
            owner_bytes + old_bytes + candidate_bytes
        );
        assert_eq!(rejected.peak_bytes, actual_peak);
    }

    #[test]
    fn memory_ledger_releases_fixed_storage_before_partial_results() {
        const OWNER_BYTES: usize = 16;
        const FIXED_BYTES: usize = 80;
        const SITE_BYTES: usize = 24;
        const PARTIAL_BYTES: usize = 30;
        const LIMIT_BYTES: usize = 140;

        let mut memory = AnalysisMemoryLedger::new(OWNER_BYTES, LIMIT_BYTES);
        memory
            .retain_after_reservation(FIXED_BYTES, "fixed test storage")
            .expect("fixed analysis storage fits");
        memory
            .retain_after_reservation(SITE_BYTES, "site test storage")
            .expect("sites coexist with fixed analysis storage");

        assert!(matches!(
            memory.preflight_add(PARTIAL_BYTES, "partial test storage"),
            Err(
                BackendDataflowAnalysisBlocker::RequestedMemoryLimitExceeded {
                    requested_bytes: 150,
                    limit_bytes: LIMIT_BYTES,
                }
            )
        ));
        assert_eq!(memory.retained_bytes, 120);

        memory
            .release(FIXED_BYTES, "fixed test storage release")
            .expect("fixed storage remains charged exactly once");
        memory
            .preflight_add(PARTIAL_BYTES, "partial test storage")
            .expect("partial results fit after fixed analysis storage drops");
        memory
            .retain_after_reservation(PARTIAL_BYTES, "partial test storage")
            .expect("successful reservation becomes retained storage");
        assert_eq!(memory.retained_bytes, 70);
        assert_eq!(memory.peak_bytes, 120);

        assert!(matches!(
            memory.preflight_add(71, "excessive simultaneous storage"),
            Err(
                BackendDataflowAnalysisBlocker::RequestedMemoryLimitExceeded {
                    requested_bytes: 141,
                    limit_bytes: LIMIT_BYTES,
                }
            )
        ));
        assert_eq!(memory.retained_bytes, 70);
        assert!(
            memory
                .retain_after_reservation(71, "over-capacity successful reserve")
                .is_err()
        );
        assert_eq!(memory.retained_bytes, 70);
        assert_eq!(memory.peak_bytes, 141);

        memory
            .release(PARTIAL_BYTES, "partial test storage release")
            .expect("temporary partial results remain charged exactly once");
        assert_eq!(memory.retained_bytes, OWNER_BYTES + SITE_BYTES);
        assert_eq!(memory.peak_bytes, 141);
    }

    #[test]
    fn work_model_charges_sorts_searches_and_limit_rejections_exactly() {
        let execution = fixture_execution("trace_events", "send_msg", 2);
        let mut observation = BackendDataflowObservation::new(&execution);

        spend_sort_and_dedup_work(&mut observation, 5).expect("five-entry sort fits");
        spend_binary_search_work(&mut observation, 5, 2).expect("two searches fit");
        assert_eq!(observation.work_units, 26);

        observation.work_units = MAX_ANALYSIS_WORK_UNITS - 1;
        assert!(matches!(
            spend_work(&mut observation, 2),
            Err(BackendDataflowAnalysisBlocker::WorkLimitExceeded {
                requested_units,
                limit_units: MAX_ANALYSIS_WORK_UNITS,
            }) if requested_units == MAX_ANALYSIS_WORK_UNITS + 1
        ));
        assert_eq!(observation.work_units, MAX_ANALYSIS_WORK_UNITS - 1);
    }

    #[test]
    fn sparse_vocabulary_closes_under_chained_trim_mappings() {
        let execution = fixture_execution("bif_reduction_cost", "reds", 1);
        let mut registers = vec![Register::Y(0)];
        let mut observation = BackendDataflowObservation::new(&execution);
        let mut memory = AnalysisMemoryLedger::new(
            observation.observation_owner_bytes,
            MAX_ANALYSIS_STORAGE_BYTES,
        );
        memory
            .retain_after_reservation(
                vec_capacity_bytes(&registers, "test register vocabulary")
                    .expect("test register allocation bytes"),
                "test register vocabulary",
            )
            .expect("test register allocation fits");

        close_vocabulary_under_frame_mappings(
            &execution,
            &mut registers,
            &mut observation,
            &mut memory,
        )
        .expect("checked trim closure");

        assert_eq!(
            registers,
            vec![Register::Y(0), Register::Y(1), Register::Y(2)]
        );
        assert_eq!(observation.vocabulary_closure_entries, 2);
        assert_eq!(observation.vocabulary_closure_rounds, 2);
        assert!(observation.vocabulary_closure_visits > 0);
        assert!(observation.vocabulary_closure_peak_capacity_bytes <= MAX_ANALYSIS_STORAGE_BYTES);
    }

    #[test]
    fn vocabulary_closure_uses_spare_capacity_without_replacement_admission() {
        let execution = fixture_execution("bif_reduction_cost", "reds", 1);

        let run = |limit_bytes| {
            let mut registers = Vec::with_capacity(3);
            registers.push(Register::Y(0));
            let initial_capacity = registers.capacity();
            let mut observation = BackendDataflowObservation::new(&execution);
            let mut memory =
                AnalysisMemoryLedger::new(observation.observation_owner_bytes, limit_bytes);
            memory
                .retain_after_reservation(
                    vec_capacity_bytes(&registers, "test register vocabulary")
                        .expect("test register capacity bytes"),
                    "test register vocabulary",
                )
                .expect("test register vocabulary fits");
            close_vocabulary_under_frame_mappings(
                &execution,
                &mut registers,
                &mut observation,
                &mut memory,
            )
            .expect("spare-capacity closure must not request a replacement buffer");
            assert_eq!(registers.capacity(), initial_capacity);
            assert_eq!(
                registers,
                vec![Register::Y(0), Register::Y(1), Register::Y(2)]
            );
            memory
        };

        let baseline = run(usize::MAX);
        let exact_peak = baseline.peak_bytes;
        let bounded = run(exact_peak);
        assert_eq!(bounded.peak_bytes, exact_peak);
    }

    #[test]
    fn frame_mapper_handles_preserve_trim_open_close_and_restore_explicitly() {
        let execution = fixture_execution("bif_reduction_cost", "binary_to_list_catch", 1);
        let restore = execution
            .actions()
            .find_map(|action| match &action.transfer.frame {
                FrameTransfer::Restore(frame) => Some((action.source.source(), *frame)),
                _ => None,
            })
            .expect("fixture restore edge");
        let mut observation = BackendDataflowObservation::new(&execution);

        assert_eq!(
            transfer_register(
                restore.0,
                Register::Y(2),
                &FrameTransfer::Preserve,
                XRegisterClobber::Preserve,
                &mut observation,
            ),
            Ok(Some(Register::Y(2)))
        );
        assert_eq!(
            transfer_register(
                restore.0,
                Register::Y(0),
                &FrameTransfer::Trim {
                    words: 2,
                    remaining: 1,
                },
                XRegisterClobber::Preserve,
                &mut observation,
            ),
            Ok(Some(Register::Y(2)))
        );
        for frame in [
            FrameTransfer::Open { slots: 1 },
            FrameTransfer::Close { slots: 1 },
        ] {
            assert!(matches!(
                transfer_register(
                    restore.0,
                    Register::Y(0),
                    &frame,
                    XRegisterClobber::Preserve,
                    &mut observation,
                ),
                Err(BackendDataflowAnalysisBlocker::InvalidFrameRegister { .. })
            ));
        }
        assert_eq!(
            transfer_register(
                restore.0,
                Register::Y(0),
                &FrameTransfer::Restore(restore.1),
                XRegisterClobber::Preserve,
                &mut observation,
            ),
            Ok(Some(Register::Y(0)))
        );
        assert!(matches!(
            transfer_register(
                restore.0,
                Register::Y(1),
                &FrameTransfer::Restore(restore.1),
                XRegisterClobber::Preserve,
                &mut observation,
            ),
            Err(BackendDataflowAnalysisBlocker::InvalidFrameRegister {
                transfer: InvalidFrameTransfer::Restore {
                    reason: InvalidRestoreCoordinate::OutsideRestoredFrame,
                    ..
                },
                ..
            })
        ));
    }

    #[test]
    fn trimmed_nested_restore_maps_overlap_and_rejects_both_invalid_regions() {
        let execution = nested_restore_execution();
        let (source, mapping) = execution
            .actions()
            .find_map(|action| match &action.transfer.frame {
                FrameTransfer::Restore(mapping)
                    if mapping.source_slots() == 2 && mapping.restored_slots() == 4 =>
                {
                    Some((action.source.source(), *mapping))
                }
                _ => None,
            })
            .expect("inner trimmed restore");
        let mut observation = BackendDataflowObservation::new(&execution);

        assert_eq!(
            transfer_register(
                source,
                Register::Y(2),
                &FrameTransfer::Restore(mapping),
                XRegisterClobber::Preserve,
                &mut observation,
            ),
            Ok(Some(Register::Y(0)))
        );
        assert_eq!(
            transfer_register(
                source,
                Register::Y(3),
                &FrameTransfer::Restore(mapping),
                XRegisterClobber::Preserve,
                &mut observation,
            ),
            Ok(Some(Register::Y(1)))
        );
        assert!(matches!(
            transfer_register(
                source,
                Register::Y(1),
                &FrameTransfer::Restore(mapping),
                XRegisterClobber::Preserve,
                &mut observation,
            ),
            Err(BackendDataflowAnalysisBlocker::InvalidFrameRegister {
                transfer: InvalidFrameTransfer::Restore {
                    reason: InvalidRestoreCoordinate::AbsentFromSource,
                    ..
                },
                ..
            })
        ));
        assert!(matches!(
            transfer_register(
                source,
                Register::Y(4),
                &FrameTransfer::Restore(mapping),
                XRegisterClobber::Preserve,
                &mut observation,
            ),
            Err(BackendDataflowAnalysisBlocker::InvalidFrameRegister {
                transfer: InvalidFrameTransfer::Restore {
                    reason: InvalidRestoreCoordinate::OutsideRestoredFrame,
                    ..
                },
                ..
            })
        ));

        let mut registers = vec![Register::Y(3)];
        let register_bytes = vec_capacity_bytes(&registers, "test register vocabulary")
            .expect("test register allocation bytes");
        let mut memory = AnalysisMemoryLedger::new(
            observation.observation_owner_bytes,
            MAX_ANALYSIS_STORAGE_BYTES,
        );
        memory
            .retain_after_reservation(register_bytes, "test register vocabulary")
            .expect("test register allocation fits");
        close_vocabulary_under_frame_mappings(
            &execution,
            &mut registers,
            &mut observation,
            &mut memory,
        )
        .expect("restore closure maps only valid overlap");
        assert!(registers.contains(&Register::Y(1)));
    }
}
