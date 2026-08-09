//! Private data-only observations for future VM text-artifact budgets.
//!
//! These values deliberately carry no map, artifact owner, VM identity,
//! address, binding, publication token, or invocation capability. They join
//! the exact prepared-build declarations to the private P1/P2 loader ledger
//! and owner-local terminal accounting, then leave the artifact dropped.

use dreamvm_native_code::{
    ArtifactKeyDigest, TEXT_ARTIFACT_UNAVAILABLE_COSTS, TextArtifactUnavailableCost,
};

/// Whether a byte extent is truthfully known before object construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextArtifactBudgetDeclaredBytes {
    /// Exact checked byte extent.
    Exact(u64),
    /// The extent depends on object emission or inspection and has no selected
    /// conservative admission envelope yet.
    UnavailableBeforeObjectInspection,
}

/// Exact prepared-build counts and truthful pre-build byte declarations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TextArtifactBudgetDeclarations {
    pub(crate) artifact_count: u64,
    pub(crate) source_entry_count: u64,
    pub(crate) definition_count: u64,
    pub(crate) rejected_entry_count: u64,
    pub(crate) local_binding_count: u64,
    pub(crate) recipe_count: u64,
    pub(crate) recipe_member_count: u64,
    pub(crate) canonical_key_bytes: TextArtifactBudgetDeclaredBytes,
    pub(crate) identity_heap_payload_bytes: TextArtifactBudgetDeclaredBytes,
    pub(crate) object_bytes: TextArtifactBudgetDeclaredBytes,
    pub(crate) text_mapped_bytes: TextArtifactBudgetDeclaredBytes,
    pub(crate) material_mapped_bytes: TextArtifactBudgetDeclaredBytes,
    pub(crate) sealed_metadata_bytes: TextArtifactBudgetDeclaredBytes,
    pub(crate) retained_requested_bytes: TextArtifactBudgetDeclaredBytes,
    pub(crate) transient_build_bytes: TextArtifactBudgetDeclaredBytes,
}

/// Outcome of the diagnostic output buffer's one exact reservation callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextArtifactObjectReservationTerminal {
    /// The exact size passed the optional diagnostic bound and allocation.
    Accepted,
    /// The exact size exceeded the diagnostic-only bound before allocation.
    RejectedByLimit,
    /// Allocation failed after the exact size was known and accepted.
    AllocationFailed,
    /// The dependency violated its documented one-reservation protocol.
    ProtocolViolation,
}

/// Pointer-free evidence from the diagnostic output-buffer protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TextArtifactObjectReservationObservation {
    /// Exact serialized size once the writer supplied its reservation.
    ///
    /// Protocol failures before that callback retain `None` rather than
    /// inventing an extent.
    pub(crate) exact_serialized_bytes: Option<u64>,
    pub(crate) diagnostic_limit_bytes: Option<u64>,
    pub(crate) allocation_attempted_before_exact_size: bool,
    pub(crate) allocation_attempted_after_exact_size: bool,
    pub(crate) terminal: TextArtifactObjectReservationTerminal,
}

/// Exact requested and mapped extents for one sealed physical map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TextArtifactMapBudgetObservation {
    pub(crate) content_bytes: u64,
    pub(crate) logical_bytes: u64,
    pub(crate) mapped_bytes: u64,
    pub(crate) internal_padding_bytes: u64,
    pub(crate) tail_padding_bytes: u64,
    pub(crate) section_count: u32,
}

/// Exact retained heap categories owned by the sealed artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TextArtifactMetadataBudgetObservation {
    pub(crate) canonical_descriptor_bytes: u64,
    pub(crate) canonical_key_bytes: u64,
    pub(crate) section_inventory_bytes: u64,
    pub(crate) definition_inventory_bytes: u64,
    pub(crate) material_inventory_bytes: u64,
    pub(crate) relocation_inventory_bytes: u64,
    pub(crate) schema_owner_bytes: u64,
    pub(crate) concrete_owner_bytes: u64,
    pub(crate) retained_schema_bytes: u64,
    pub(crate) retained_heap_bytes: u64,
    pub(crate) source_map_bytes: u64,
    pub(crate) platform_unwind_bytes: u64,
}

/// Exact P1/P2 artifact dimensions after seal and before final drop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TextArtifactBudgetActuals {
    pub(crate) object_bytes: u64,
    pub(crate) text: TextArtifactMapBudgetObservation,
    pub(crate) material: Option<TextArtifactMapBudgetObservation>,
    pub(crate) logical_bytes: u64,
    pub(crate) mapped_bytes: u64,
    pub(crate) padding_bytes: u64,
    pub(crate) metadata: TextArtifactMetadataBudgetObservation,
    pub(crate) retained_requested_bytes: u64,
    pub(crate) material_payload_bytes: u64,
    pub(crate) relocation_field_bytes: u64,
    pub(crate) p1_build_scratch_peak_bytes: u64,
    pub(crate) p2_seal_scratch_peak_bytes: u64,
    pub(crate) transient_peak_bytes: u64,
    pub(crate) unavailable_costs:
        [TextArtifactUnavailableCost; TEXT_ARTIFACT_UNAVAILABLE_COSTS.len()],
}

/// Remaining reservation bytes after joining declarations to actuals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TextArtifactBudgetSlack {
    pub(crate) object_bytes: TextArtifactBudgetDeclaredBytes,
    pub(crate) text_mapped_bytes: TextArtifactBudgetDeclaredBytes,
    pub(crate) material_mapped_bytes: TextArtifactBudgetDeclaredBytes,
    pub(crate) sealed_metadata_bytes: TextArtifactBudgetDeclaredBytes,
    pub(crate) retained_requested_bytes: TextArtifactBudgetDeclaredBytes,
    pub(crate) transient_build_bytes: TextArtifactBudgetDeclaredBytes,
}

/// Isolated physical-owner accounting at one observation boundary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TextArtifactAccountingObservation {
    pub(crate) load_attempts: u64,
    pub(crate) build_failures: u64,
    pub(crate) successful_loads: u64,
    pub(crate) drafts_constructed: u64,
    pub(crate) object_bytes_received: u64,
    pub(crate) object_bytes_retired: u64,
    pub(crate) scratch_retirements: u64,
    pub(crate) maps_created: u64,
    pub(crate) mapped_bytes_created: u64,
    pub(crate) relocation_writes: u64,
    pub(crate) final_owner_drops: u64,
    pub(crate) proven_map_drop_completions: u64,
    pub(crate) proven_mapped_bytes_retired: u64,
    pub(crate) unconfirmed_map_reclaims: u64,
    pub(crate) unconfirmed_mapped_bytes: u64,
    pub(crate) contained_dependency_unwinds: u64,
    pub(crate) saturated: bool,
}

impl TextArtifactAccountingObservation {
    pub(crate) fn load_terminals_conserve(self) -> bool {
        !self.saturated
            && self
                .build_failures
                .checked_add(self.successful_loads)
                .is_some_and(|terminals| terminals == self.load_attempts)
    }

    pub(crate) fn final_owner_terminals_conserve(self, live_owners: u64) -> bool {
        !self.saturated
            && self
                .final_owner_drops
                .checked_add(live_owners)
                .is_some_and(|terminals| terminals == self.drafts_constructed)
    }

    pub(crate) fn map_terminals_conserve(self, live_maps: u64, live_mapped_bytes: u64) -> bool {
        if self.saturated {
            return false;
        }
        let Some(map_terminals) = self
            .proven_map_drop_completions
            .checked_add(self.unconfirmed_map_reclaims)
            .and_then(|terminals| terminals.checked_add(live_maps))
        else {
            return false;
        };
        let Some(byte_terminals) = self
            .proven_mapped_bytes_retired
            .checked_add(self.unconfirmed_mapped_bytes)
            .and_then(|terminals| terminals.checked_add(live_mapped_bytes))
        else {
            return false;
        };
        self.maps_created == map_terminals
            && self.mapped_bytes_created == byte_terminals
            && self.contained_dependency_unwinds == self.unconfirmed_map_reclaims
    }
}

/// Stable diagnostic phase that produced a typed non-artifact terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextArtifactBudgetFailureStage {
    KeyValidation,
    Planning,
    ConsumerProjection,
    Preparation,
    ObjectEmission,
    ObjectOutputReservation,
    P1Load,
    P2Seal,
    ObservationJoin,
}

/// Typed diagnostic failure without exposing its private backend error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TextArtifactBudgetFailure {
    pub(crate) stage: TextArtifactBudgetFailureStage,
    pub(crate) detail: String,
}

/// Final state of one-pass budget observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TextArtifactBudgetTerminal {
    Completed,
    NoDefinitions { rejected_entry_count: u64 },
    Rejected(TextArtifactBudgetFailure),
}

/// One complete pointer-free diagnostic observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TextArtifactBudgetObservation {
    pub(crate) artifact: ArtifactKeyDigest,
    pub(crate) source_entry_count: u64,
    pub(crate) declarations: Option<TextArtifactBudgetDeclarations>,
    pub(crate) object_reservation: Option<TextArtifactObjectReservationObservation>,
    pub(crate) actuals: Option<TextArtifactBudgetActuals>,
    pub(crate) slack: Option<TextArtifactBudgetSlack>,
    pub(crate) accounting_while_live: Option<TextArtifactAccountingObservation>,
    pub(crate) accounting_after_drop: Option<TextArtifactAccountingObservation>,
    pub(crate) terminal: TextArtifactBudgetTerminal,
}

impl TextArtifactBudgetObservation {
    pub(crate) fn rejected(
        artifact: ArtifactKeyDigest,
        source_entry_count: u64,
        declarations: Option<TextArtifactBudgetDeclarations>,
        object_reservation: Option<TextArtifactObjectReservationObservation>,
        accounting_after_drop: Option<TextArtifactAccountingObservation>,
        stage: TextArtifactBudgetFailureStage,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            artifact,
            source_entry_count,
            declarations,
            object_reservation,
            actuals: None,
            slack: None,
            accounting_while_live: None,
            accounting_after_drop,
            terminal: TextArtifactBudgetTerminal::Rejected(TextArtifactBudgetFailure {
                stage,
                detail: detail.into(),
            }),
        }
    }
}

/// Private result of traversing the real P1/P2 loader and final-drop seam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TextArtifactLoaderBudgetObservation {
    pub(crate) actuals: Option<TextArtifactBudgetActuals>,
    pub(crate) accounting_while_live: Option<TextArtifactAccountingObservation>,
    pub(crate) accounting_after_drop: TextArtifactAccountingObservation,
    pub(crate) failure: Option<TextArtifactBudgetFailure>,
}
