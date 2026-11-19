//! Own the code available to one DREAM VM: the module registry, the runtime
//! code search path, embedded application and runtime archives, OTP boot
//! scripts, and the code-management half of purge and `on_load`.
//!
//! Most application authors do not use this crate directly. The embedding API
//! called `Node` is provided by `dreamvm-native` and is obtained from
//! `Vm::node()`. This crate is for runtime integrations that also own the
//! scheduler drive loop, process table, and interpreter.
//!
//! # Example
//!
//! Constructing a registry and a code path performs no I/O. Loading modules
//! from disk starts with [`CodePath::resolve_module`]; an owning scheduler then
//! prepares, activates, and publishes the resolved generation.
//!
//! ```
//! use std::sync::Arc;
//!
//! use dreamvm_atom_table::AtomTable;
//! use dreamvm_code_server::{CodePath, CodeServer};
//! use dreamvm_term::VmIdentityDomain;
//!
//! let path = CodePath::from_dirs([]);
//! let server = CodeServer::new(VmIdentityDomain::new(), Arc::new(AtomTable::default()));
//! assert!(path.is_empty());
//! assert!(server.is_empty());
//! ```
//!
//! # Background: the `code_server`
//!
//! OTP's `code_server` keeps at most two versions of every module loaded at
//! once: the *current* version used for new calls, and an *old* version
//! retained while any process still has a frame executing in it. A hot reload
//! stages a replacement as a non-callable candidate, runs the module's
//! `on_load` hook against it, and on success moves the previous current to old
//! before publishing the candidate as current. This is the foundation of
//! Erlang's hot code reloading.
//!
//! Purging reclaims the old version. A *soft* purge (`code:soft_purge/1`)
//! refuses and returns `false` if any process is still executing old code; a
//! *hard* purge (`code:purge/1`) kills every such process and then removes
//! old. The decision about which processes hold a live old frame belongs to
//! the interpreter, where process stacks live; this crate owns the
//! decision-free registry transitions and the `on_load` finalization seam.
//!
//! # Main entry points
//!
//! - [`CodeServer`]: the module registry with current, old, and pending
//!   candidate generations.
//! - [`CodePath`]: the ordered code search path, resolving a module name to
//!   `.beam` bytes from the filesystem, `.ez` archives, escripts, and embedded
//!   archives.
//! - [`EmbeddedArchive`]: an immutable ZIP-backed file tree served from a
//!   synthetic root.
//! - [`RuntimeBundle`]: the selected OTP and Elixir runtime archives plus
//!   assembled applications for one VM.
//! - [`BootScript`]: a parsed OTP `.boot` file ready to harvest
//!   path directives from.
//!
//! # Related crates
//!
//! Embedding applications use `dreamvm-native`, which assembles a `Vm` and
//! exposes the `Node` surface. BEAM bytecode parsing lives in `dreamvm-loader`
//! and executable IR lowering in `dreamvm-ir`; this crate resolves and reads
//! bytes and then hands them to those crates. The scheduler (`dreamvm-sched`)
//! drives the live `on_load` hook, dispatch tables, and purge orchestration
//! against the registry primitives exposed here.
//!
//! # Runtime stance
//!
//! The registry, code path, purge primitives, and boot-script projection are
//! synchronous and perform no allocation on the dispatch hot path: ordinary
//! cross-module calls resolve through scheduler-owned snapshots, not through
//! the registry. The single async seam is [`async_loader::load_beam_file`],
//! which reads `.beam` bytes through `tokio::fs` so a hot reload does not
//! block a scheduler worker. Feature flags are not exposed; runtime selection
//! is fixed at build time through the embedded archives this crate consumes.

mod activated_bytecode;
#[doc(hidden)]
pub use activated_bytecode::{
    ActivatedBytecode, PackedBif0, PackedBif1, PackedBif2, PackedCompareBranch, PackedCompareOp,
    PackedInsn, PackedMakeFun3, PackedMapLookup, PackedMapLookupKeys, PackedMapLookupView,
    PackedOpcode, PackedRecordUpdate, PackedValueSource,
};
mod activated_module;
pub use dreamvm_core_code::{
    application_bundle, artifacts, boot, code_path, embedded, ez_archive, runtime_bundle,
};
pub mod async_loader;
pub mod boot_image_admission;
pub mod nif_interception;
pub use dreamvm_core_code::register_nif_interception;
#[doc(hidden)]
pub use inventory;
mod code_permission;
pub mod registry;

#[doc(hidden)]
pub use activated_module::ActivatedNifDescriptor;
#[doc(hidden)]
pub use activated_module::{
    ActivatedExecutionModule, ActivatedImport, COLD_OBSERVATION_DECLINED_FOR_GENERATION,
    ColdWarmupObservation,
};
#[doc(hidden)]
pub use activated_module::{ActivatedModuleOperandRef, ActivatedModuleOperandRejection};
pub use application_bundle::{
    APPLICATION_FILE_MODE, APPLICATION_INDEX_HEADER, ApplicationBundle, ApplicationBundleError,
    EmbeddedApplication, MAX_APP_RESOURCE_BYTES, MAX_APPLICATION_FILE_BYTES, MAX_APPLICATION_FILES,
    MAX_APPLICATION_TOTAL_BYTES, validate_application_archive, validate_application_identity,
};
pub use artifacts::{
    App, AppResourceError, SysConfig, SysConfigError, VmArgs, VmArgsError, parse_app_resource,
    parse_sys_config, parse_vm_args, vm_args_code_dirs,
};
pub use async_loader::{AsyncLoaderError, load_beam_file};
pub use boot::{
    ApplyEntry, BootInstruction, BootScript, BootScriptError, KernelProcessEntry, ResolveError,
    parse_boot_script,
};
pub use boot_image_admission::{
    BootImageAdmission, BootImageFallback, CodePathBootImageExt, PrepareResolvedModuleError,
    PreparedResolvedModule, prepare_resolved_module,
};
pub use code_path::{
    CodePath, CodePathSources, ModuleReadError, ModuleReadErrorKind, ModuleSourceKind,
    OBJFILE_EXTENSION, ResolvedModule,
};
pub use dreamvm_core_code::MAX_ARCHIVE_ENTRY_BYTES;
pub use embedded::{
    EMBEDDED_ELIXIR_ROOT, EMBEDDED_OTP_ROOT, EmbeddedArchive, EmbeddedFileMetadata,
    EmbeddedFileType,
};
pub use registry::{
    ActivatedModuleBatchClaim, ModuleActivationBatchPreparationFailure,
    ModuleActivationBatchPreparationRejection, ModuleActivationBatchReservationFailure,
    ModuleActivationBatchReservationRejection, ModuleActivationFailure, StageModuleInvariantError,
};
pub use registry::{
    BootLoadPosition, BootLoadedClaim, BootLoadedEntry, BootLoadedNotification,
    BootLoadedRejection, CallLinkPublicationGuard, CallableGenerationAdmission,
    CallableGenerationLease, CallableGenerationLifecycle, CallableGenerationObserver,
    CallableGenerationRetry, CallableGenerationSnapshot, CallablePurgeResolution,
    CallablePurgeToken, CallablePurgeTokenError, CodeServer, CommittedGenerationLifecycle,
    CommittedGenerationSnapshot, DeleteResult, GenerationCommitError, GenerationCommitReceipt,
    GenerationSealCompletion, GenerationSealError, LoadBinaryStageState, LoadResult,
    LoadedFilename, ModuleActivationResolution, ModuleActivationRetry, ModuleEntry,
    ModuleGeneration, ModuleSnapshot, NativeGenerationAdmissionLease, NativeGenerationBindingClaim,
    NativeGenerationBindingRefusal, NativeGenerationBindingRejection, OldCodeScanIdentity,
    PendingModule, PendingModuleError, PendingOnLoadExecutionLease, PendingOnLoadState,
    PrepareCallablePurge, PrepareFailedOnLoadPurgeError, RollbackResult, StageModuleError,
    StagedModuleToken,
};
#[doc(hidden)]
pub use registry::{CodeServerLinkDirectory, CodeTraceBarrier, ExportLinkCell, ModuleLinkCell};
/// Rustler module-keyed `init!` load-transaction compatibility types.
///
/// DREAM-native extensions should use basename-keyed NIF interception and the
/// ordinary runtime assembly path.
#[doc(hidden)]
pub use registry::{
    ModuleNifFinalizeError, ModuleNifLoadAttempt, ModuleNifLoadCompletion, ModuleNifLoadResult,
};
pub use runtime_bundle::{
    RuntimeArchiveError, RuntimeBundle, RuntimeBundleError, RuntimeBundleProvenance,
    RuntimeProfile, RuntimeProfileParseError,
};

#[doc(hidden)]
pub use code_permission::{
    CodePermission, CodePermissionAdmission, CodePermissionPurpose, CodePermissionRejection,
    CodePermissionRetry,
};
