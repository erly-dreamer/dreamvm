//! Erlang Term Storage for a DREAM VM.
//!
//! Provide VM-scoped ETS tables, ownership and heir transfer, match
//! specifications, snapshot I/O, and the `ets:*` BIF dispatch tables that the
//! interpreter calls into. Each VM owns one [`EtsRegistry`] as its table
//! directory; tables are shared as `Arc<Table>` and each table synchronizes
//! its own metadata and storage independently.
//!
//! Most application authors do not use this crate directly. BEAM code reaches
//! ETS through the `ets:*` BIFs, which the interpreter routes to the
//! [`ETS_BIF_REGISTRY`] dispatch table. Runtime integrations that own the
//! scheduler drive loop construct an [`EtsRegistry`] and call
//! [`EtsRegistry::handle_owner_exit`] on process exit via [`EtsOwnerExitHook`].
//!
//! # Example
//!
//! Creating a named table, inserting an object, and reading it back. The
//! registry is shared across scheduler threads behind a `RwLock`:
//!
//! ```no_run
//! use std::sync::{Arc, RwLock};
//!
//! use dreamvm_ets::{EtsRegistry, TableOptions};
//! use dreamvm_term::{Term, VmIdentityDomain};
//!
//! let identity_domain = VmIdentityDomain::new();
//! let caller = identity_domain.mint_pid(1, 0)?;
//! let registry = Arc::new(RwLock::new(EtsRegistry::new(identity_domain)));
//! let name: erly_symbols::Atom = "scores".parse().unwrap();
//!
//! // A named table is reachable by its atom name from any process.
//! registry.write().unwrap().new_table(
//!     Term::atom(name.clone()),
//!     TableOptions { named_table: true, ..Default::default() },
//!     caller.clone(),
//! )?;
//!
//! let tid = Term::atom(name);
//! registry.read().unwrap().insert(
//!     &tid,
//!     &caller,
//!     Term::tuple(vec![Term::int(1), Term::int(100)]),
//! )?;
//!
//! // Each object-returning read copies terms into the caller's arena, so a
//! // later mutation cannot change what was read here.
//! let rows = registry.read().unwrap().lookup(&tid, &caller, Term::int(1))?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Background: ETS for Rust readers
//!
//! Erlang Term Storage (ETS) is the BEAM's shared in-memory key-value store.
//! Unlike a Rust `HashMap`, an ETS table outlives the process that created it:
//! each table has one owner process, and when that process exits the table is
//! either destroyed or transferred to a configured heir process. Tables come in
//! four kinds (`set`, `ordered_set`, `bag`, `duplicate_bag`) with three access
//! modes (`public`, `protected`, `private`).
//!
//! Objects cross an explicit ownership boundary. Writes detach terms into
//! table-owned off-heap storage, and object-returning reads copy terms into the
//! caller's current arena. This keeps process garbage collection from
//! invalidating table data, and keeps a later table mutation from changing an
//! earlier read.
//!
//! Resident execution preserves the same rule with a stopped, root-inventoried
//! transaction. Point lookup, element lookup, membership, key deletion, and
//! `take/2` borrow a version-qualified route. Element lookup selects the field
//! from each table-owned object without exposing the object owner, and retains
//! the `lookup_element/4` default as a process root until the result commits.
//! `take/2` retains the imported result list until its exact bucket removal
//! commits, so retry cannot expose either half of the operation. Set and
//! ordered-set insertion detach the tuple key and object before preparing an
//! unpublished replacement. Publication is one generation-checked commit; an
//! allocation refusal or stale generation cannot expose a partial update.
//!
//! # Main entry points
//!
//! - [`EtsRegistry`] owns the per-VM table directory: creation, lookup by id
//!   or name, destruction, and every `ets:*` operation.
//! - [`Table`] is a single table, resolved as `Arc<Table>` from the registry
//!   and locked at the storage level rather than around the whole table.
//! - [`TableOptions`] captures the `ets:new/2` options (type, access, keypos,
//!   named table, heir, read and write concurrency).
//! - [`compile_match_spec`] and [`MatchSpec`] compile the match-spec programs
//!   used by `ets:select/2`, `ets:match/2`, and tracing.
//! - [`ETS_BIF_REGISTRY`] and [`ETS_HO_BIF_REGISTRY`] are the static dispatch
//!   tables the interpreter consults for every `ets:*/N` call.
//! - [`EtsOwnerExitHook`] carries the owner PID the scheduler passes to
//!   [`EtsRegistry::handle_owner_exit`] on process exit.
//!
//! # Related crates
//!
//! Application authors use the facade crate `dreamvm-native`, which exposes ETS
//! through the BEAM BIF surface driven by the `dreamvm-interp` interpreter. The
//! `erly-ets-snapshot` and `erly-disk-log` format crates own the on-disk
//! representation used by `ets:tab2file` and `ets:file2tab`.
//! Snapshot restore returns the same public handle shape as `ets:new/2`: the
//! table-name atom for a named table and an ETS magic-reference tid for an
//! unnamed table. That returned handle is immediately valid for lookup and
//! every other ETS operation; the registry's numeric [`TableId`] never crosses
//! the BEAM boundary.
//! Public table arguments accept a named-table atom or an ETS magic-reference
//! tid. Ordinary `ets:info/1,2` items return `undefined` for a missing name or
//! stale ETS tid but raise `badarg` for ordinary references and other term
//! shapes. OTP dispatches the diagnostic `binary` item before that ordinary
//! lookup, so `ets:info(Missing, binary)` raises `badarg`. Hash-backed
//! `next`/`prev` navigation also requires its anchor to be
//! present; ordered tables accept a missing anchor and search by term order.
//! `ets:info(T, stats)` returns the OTP eight-field hash-statistics shape using
//! DREAM's open-addressed backend geometry, while ordered tables return
//! `false`. `ets:info(T, binary)` freezes one table publication, walks its
//! table-owned terms in bounded slices, and describes every retained large
//! binary occurrence, including repeated aliases of one shared sub-binary
//! allocation. Inline binaries do not have a refcounted owner and are omitted.
//! The exported internal protocol used by stdlib is native too:
//! `internal_request_all/0` returns a fresh ref and queues the scheduler-count
//! `{Ref, Tables}` replies, while `internal_delete_all/2` and
//! `internal_select_delete/2` preserve exact counts, write access, and atomic
//! full-table mutation.
//!
//! # Runtime stance and limitations
//!
//! `dreamvm-ets` is runtime-bound: it owns mutable table state and uses
//! `std::sync` locks (`RwLock`, atomics) rather than async primitives. The
//! scheduler is responsible for wrapping the registry in an `RwLock` and for
//! invoking the owner-exit hook; the crate does not pick an async runtime.
//!
//! `{read_concurrency, true}` selects sharded storage for keyed read scaling.
//! The `write_concurrency` and `decentralized_counters` options are parsed,
//! retained, restored from snapshots, and reported by `ets:info/2`, but they do
//! not select distinct storage or counter implementations. The table count
//! limit defaults to OTP's 8192 and is raised with the `+e` flag.

#![forbid(unsafe_code)]

#[cfg(not(feature = "term-heap-kernel-migration"))]
mod error;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod ets_bif_table;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod match_spec;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod ordered_tree;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod owner_exit;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod registry;
#[cfg(feature = "term-heap-kernel-migration")]
mod selected_ordered_store;
#[cfg(feature = "term-heap-kernel-migration")]
mod selected_registry;
#[cfg(feature = "term-heap-kernel-migration")]
mod selected_store;
#[cfg(feature = "term-heap-kernel-migration")]
mod selected_trace_match;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod table;
mod types;

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use error::{EtsCause, EtsError};
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use ets_bif_table::{
    ETS_BIF_REGISTRY, ETS_HO_BIF_REGISTRY, EtsBifEntry, EtsBifFn, EtsBifTable, EtsHoBifEntry,
    EtsHoBifTable, FoldKind,
};
// `Pattern` and `Expr` are the field types of `MatchSpecClause`'s public
// `head` / `guards` / `result`, so they are nameable here rather than only
// inside the private module that defines them.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use match_spec::{
    Expr, MatchEnv, MatchSpec, MatchSpecClause, MatchSpecCompileError, Pattern, TraceActions,
    TraceFlagAction, TraceMatchResult, compile_match_spec, compile_match_spec_cached,
    compile_trace_match_spec, term_to_list, validate_trace_match_spec, vec_to_list,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use owner_exit::EtsOwnerExitHook;
// `Tab2FileMeta` is `EtsRegistry::tab2file_meta`'s return type.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use registry::{
    EtsRegistry, EtsTableSnapshot, Tab2FileMeta, parse_table_options, resume_ets_fold,
};
#[cfg(feature = "term-heap-kernel-migration")]
pub use selected_ordered_store::{
    ResidentEtsOrderedCandidate, ResidentEtsOrderedCommitFailure, ResidentEtsOrderedCommitOutcome,
    ResidentEtsOrderedMissingRoute, ResidentEtsOrderedMutationKind, ResidentEtsOrderedObjectCursor,
    ResidentEtsOrderedPrepareFailure, ResidentEtsOrderedPreparedVersion,
    ResidentEtsOrderedQueryRoute, ResidentEtsOrderedQueryStep, ResidentEtsOrderedRejection,
    ResidentEtsOrderedRouteFailure, ResidentEtsOrderedSelectedRoute,
    ResidentEtsOrderedSnapshotCursor, ResidentEtsOrderedStoreVersion, ResidentEtsOrderedTable,
    ResidentEtsOrderedTableMutation, ResidentEtsOrderedTablePrepareFailure,
    ResidentEtsOrderedTableQueryStep, ResidentEtsOrderedTableRouteFailure,
    ResidentEtsOrderedTableSnapshot,
};
#[cfg(feature = "term-heap-kernel-migration")]
pub use selected_registry::{
    ResidentAcTabApplicationMasters, ResidentAcTabApplicationMastersStep, ResidentAcTabHostKey,
    ResidentAcTabHostQuery, ResidentAcTabHostQueryRejection, ResidentAcTabHostQueryStep,
    ResidentEtsBinaryInfoCursor, ResidentEtsBinaryInfoProgress, ResidentEtsBinaryInfoRejection,
    ResidentEtsCreateCommitFailure, ResidentEtsCreateFailure, ResidentEtsCreateOptions,
    ResidentEtsCreatePreparationFailure, ResidentEtsCreateRequest, ResidentEtsDeleteFailure,
    ResidentEtsDeleteReceipt, ResidentEtsDirectorySnapshot, ResidentEtsDirectorySnapshotFailure,
    ResidentEtsInfoItem, ResidentEtsInfoSnapshot, ResidentEtsInfoStatistics, ResidentEtsInfoValue,
    ResidentEtsOwnerExitBatch, ResidentEtsOwnerTransfer, ResidentEtsPreparedCreate,
    ResidentEtsPublicHandle, ResidentEtsRegistry, ResidentEtsTable, ResidentEtsTableLookup,
    ResidentEtsTid, ResidentEtsTidClass,
};
#[cfg(feature = "term-heap-kernel-migration")]
pub use selected_store::{
    ResidentEtsHashCommitFailure, ResidentEtsHashCommitOutcome, ResidentEtsHashMutationKind,
    ResidentEtsHashPreparedTableMutation, ResidentEtsHashTable, ResidentEtsHashTablePrepareFailure,
    ResidentEtsHashTableQueryRoute, ResidentEtsHashTableRemovalFailure,
    ResidentEtsHashTableSelectedRoute, ResidentEtsHashTableSnapshot, ResidentEtsSetCommitFailure,
    ResidentEtsSetCommitOutcome, ResidentEtsSetCommitRejection, ResidentEtsSetMutationKind,
    ResidentEtsSetPreparedMutation, ResidentEtsSetTable, ResidentEtsSetTableSnapshot,
};
#[cfg(feature = "term-heap-kernel-migration")]
pub use selected_trace_match::{
    MAX_SELECTED_TRACE_PATTERN_NODES, SelectedEtsPatternMatchCapacity,
    SelectedEtsPatternMatchProgress, SelectedEtsPatternMatchRejection,
    SelectedEtsPatternMatchWorkspace, SelectedTraceBodyOutcome, SelectedTraceCallOpcode,
    SelectedTraceInputPathId, SelectedTraceInputPathStep, SelectedTraceInputRole,
    SelectedTraceMatchCompileCapacity, SelectedTraceMatchCompileFailure,
    SelectedTraceMatchCompileProgress, SelectedTraceMatchCompileRejection,
    SelectedTraceMatchCompileWorkspace, SelectedTraceMatchEvaluationCapacity,
    SelectedTraceMatchEvaluationFailure, SelectedTraceMatchEvaluationProgress,
    SelectedTraceMatchEvaluationRejection, SelectedTraceMatchEvaluationWorkspace,
    SelectedTraceMatchProgram, SelectedTraceProgramLiteralCapacity,
    SelectedTraceProgramLiteralCursor, SelectedTraceProgramLiteralFailure,
    SelectedTraceProgramLiteralProgress, SelectedTraceProgramLiteralRejection,
    SelectedTraceProgramNode, SelectedTraceProgramNodeShape, SelectedTraceResolvedFlagAction,
    SelectedTraceSemanticOperation, SelectedTraceSemanticReply, SelectedTraceSemanticRequest,
    SelectedTraceValueRecipeId, SelectedTraceValueRecipeOpcode, SelectedTraceValueRecipeView,
    SelectedTraceValueShape,
};
// `HeirConfig` is `TableOptions::heir`'s type and `Stored` is the type of that
// variant's `data` field, so both are nameable from the root.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use table::{HeirConfig, Stored, Table, TableOptions};
pub use types::{AccessMode, TableId, TableType, WriteConcurrency, effective_write_concurrency};
