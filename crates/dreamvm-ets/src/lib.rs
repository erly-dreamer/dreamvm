//! Process-independent Erlang Term Storage for DREAM.
//!
//! [`ResidentEtsRegistry`] owns the VM-qualified table directory. Tables keep
//! metadata and immutable object versions separate from process heaps. The
//! selected interpreter validates an `ets:*` call and asks the scheduler to
//! settle it with complete process roots; this crate never receives a live
//! process word.
//!
//! A named table is addressed by its canonical atom. An anonymous table is
//! addressed by a payload-bearing magic reference. An internal [`TableId`]
//! never becomes a BEAM handle. Each table retains its owner, access mode,
//! optional heir, and independently owned object roots.
//!
//! Mutations prepare unpublished versions. The scheduler imports any result
//! into its process heap before a generation-checked table commit; refusal
//! keeps the source and route for retry. Owner exit removes unheired tables or
//! returns typed heir transfers for scheduler publication.
//!
//! [`SelectedTraceMatchCompileWorkspace`] compiles a retained owned pattern
//! into rootless syntax and operation metadata. The interpreter supplies
//! resident term semantics through bounded requests. The [crate scope]
//! documents the selected operation boundary and current limitations.
//!
//! [crate scope]: ../../../docs/crates/dreamvm-ets.md

#![forbid(unsafe_code)]

pub mod core_rehost;
pub use core_rehost::core_bif_link_anchor;

mod selected_ordered_store;
#[cfg(feature = "ordered-slot-rank")]
#[doc(hidden)]
pub use selected_ordered_store::ResidentEtsOrderedSlotCursor;

mod selected_registry;

mod selected_store;

mod selected_trace_match;

#[doc(hidden)]
pub mod selected_literal_build;
mod types;

pub use selected_ordered_store::{
    ResidentEtsOrderedBorrowedLookup, ResidentEtsOrderedCandidate, ResidentEtsOrderedCommitFailure,
    ResidentEtsOrderedCommitOutcome, ResidentEtsOrderedMissingRoute,
    ResidentEtsOrderedMutationKind, ResidentEtsOrderedObjectCursor,
    ResidentEtsOrderedPrepareFailure, ResidentEtsOrderedPreparedVersion,
    ResidentEtsOrderedQueryRoute, ResidentEtsOrderedQueryStep, ResidentEtsOrderedRejection,
    ResidentEtsOrderedRouteFailure, ResidentEtsOrderedSelectedRoute,
    ResidentEtsOrderedSnapshotCursor, ResidentEtsOrderedStoreVersion, ResidentEtsOrderedTable,
    ResidentEtsOrderedTableMutation, ResidentEtsOrderedTablePrepareFailure,
    ResidentEtsOrderedTableQueryStep, ResidentEtsOrderedTableRouteFailure,
    ResidentEtsOrderedTableSnapshot,
};

pub use selected_registry::{
    ResidentAcTabApplicationMasters, ResidentAcTabApplicationMastersStep, ResidentAcTabHostKey,
    ResidentAcTabHostQuery, ResidentAcTabHostQueryRejection, ResidentAcTabHostQueryStep,
    ResidentEtsBinaryInfoCursor, ResidentEtsBinaryInfoFailure, ResidentEtsBinaryInfoProgress,
    ResidentEtsBinaryInfoRejection, ResidentEtsClearRejection, ResidentEtsClearRetirement,
    ResidentEtsCreateCommitFailure, ResidentEtsCreateFailure, ResidentEtsCreateOptions,
    ResidentEtsCreatePreparationFailure, ResidentEtsCreateRequest, ResidentEtsDeleteFailure,
    ResidentEtsDeleteReceipt, ResidentEtsDirectoryGuard, ResidentEtsDirectorySnapshot,
    ResidentEtsDirectorySnapshotFailure, ResidentEtsFixationExitScan, ResidentEtsFixationExitStep,
    ResidentEtsFixationObservation, ResidentEtsFixationRejection, ResidentEtsFixationSnapshot,
    ResidentEtsFixationTime, ResidentEtsHostTableInfo, ResidentEtsInfoItem,
    ResidentEtsInfoSnapshot, ResidentEtsInfoStatistics, ResidentEtsInfoValue,
    ResidentEtsOwnerExitBatch, ResidentEtsOwnerTransfer, ResidentEtsOwnerTransferPublisher,
    ResidentEtsPreparedClear, ResidentEtsPreparedCreate, ResidentEtsPreparedFixation,
    ResidentEtsPreparedGiveAway, ResidentEtsPreparedRename, ResidentEtsPreparedSetOptions,
    ResidentEtsPublicHandle, ResidentEtsRawKeyCursor, ResidentEtsRawKeyRejection,
    ResidentEtsRawLookupCursor, ResidentEtsRegistry, ResidentEtsRenameRejection,
    ResidentEtsSetOptions, ResidentEtsSetOptionsRejection, ResidentEtsSlotCursor, ResidentEtsTable,
    ResidentEtsTableLookup, ResidentEtsTid, ResidentEtsTidClass, ResidentEtsTryHostSnapshotFailure,
};

pub use selected_store::{
    ResidentEtsHashCommitFailure, ResidentEtsHashCommitOutcome, ResidentEtsHashMutationKind,
    ResidentEtsHashPreparedTableMutation, ResidentEtsHashTable, ResidentEtsHashTablePrepareFailure,
    ResidentEtsHashTableQueryRoute, ResidentEtsHashTableRemovalFailure,
    ResidentEtsHashTableSelectedRoute, ResidentEtsHashTableSnapshot, ResidentEtsSetCommitRejection,
};

pub use selected_trace_match::{
    MAX_SELECTED_TRACE_PATTERN_NODES, SelectedEtsCompiledMatchSpec,
    SelectedEtsPatternMatchCapacity, SelectedEtsPatternMatchProgress,
    SelectedEtsPatternMatchRejection, SelectedEtsPatternMatchWorkspace,
    SelectedMatchSpecDiagnosticNodeCursor, SelectedMatchSpecDiagnosticNodeProgress,
    SelectedMatchSpecDiagnosticNodeRejection, SelectedMatchSpecLintDiagnostic,
    SelectedMatchSpecLintDialect, SelectedMatchSpecLintIndexedDiagnostics,
    SelectedMatchSpecLintProgress, SelectedMatchSpecLintReport, SelectedMatchSpecLintSeverity,
    SelectedMatchSpecLintWorkspace, SelectedMatchSpecTestFailure, SelectedMatchSpecTestProgress,
    SelectedMatchSpecTestWorkspace, SelectedTraceBodyOutcome, SelectedTraceCallOpcode,
    SelectedTraceInputPathId, SelectedTraceInputPathStep, SelectedTraceInputRole,
    SelectedTraceMatchCompileCapacity, SelectedTraceMatchCompileFailure,
    SelectedTraceMatchCompileProgress, SelectedTraceMatchCompileRejection,
    SelectedTraceMatchCompileWorkspace, SelectedTraceMatchEvaluationCapacity,
    SelectedTraceMatchEvaluationFailure, SelectedTraceMatchEvaluationProgress,
    SelectedTraceMatchEvaluationRejection, SelectedTraceMatchEvaluationWorkspace,
    SelectedTraceMatchProgram, SelectedTraceOrderedChildren, SelectedTraceOrderedClauseSource,
    SelectedTraceProgramLiteralCapacity, SelectedTraceProgramLiteralCursor,
    SelectedTraceProgramLiteralFailure, SelectedTraceProgramLiteralProgress,
    SelectedTraceProgramLiteralRejection, SelectedTraceProgramNode, SelectedTraceProgramNodeShape,
    SelectedTraceResolvedFlagAction, SelectedTraceSemanticOperation, SelectedTraceSemanticReply,
    SelectedTraceSemanticRequest, SelectedTraceValueRecipeId, SelectedTraceValueRecipeOpcode,
    SelectedTraceValueRecipeView, SelectedTraceValueShape,
};
pub use types::{AccessMode, TableId, TableType, WriteConcurrency, effective_write_concurrency};
