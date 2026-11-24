#![forbid(unsafe_code)]

//! Runtime integration for embedding DREAM and hosting Rust services and
//! receive-loop processes (`async_task`, `thread`, `fiber`, `TypedGenServer`,
//! and OTP supervision) as first-class BEAM actors.

pub mod blocking;
#[cfg(feature = "beam")]
mod blocking_pool_info;
pub mod boot_error;
pub mod captured_funs;
pub mod child_commands;
#[cfg(feature = "beam")]
mod code_info;
pub mod compile;
pub mod core_host;
/// Interactive development listener-handoff and reload outcome helpers.
pub mod dev {
    pub use crate::dev_handoff::*;
    pub use dreamvm_nif::core_codec::OwnedTerm;
    pub use dreamvm_resources::{ResourceReloadAction, ServiceReloadAction};
}
mod dev_handoff;
#[cfg(feature = "beam")]
pub mod distribution;
/// Run an embedded [`Vm`] as a distributed Erlang node (`NamedVm`, `VmCluster`).
#[cfg(feature = "cluster")]
pub mod embedded_node;
/// Compatibility module alias for [`embedded_node`].
#[cfg(feature = "cluster")]
pub use embedded_node as embedded;
#[cfg(feature = "cluster")]
pub use embedded_node::{
    NamedNodeConfig, NamedNodeError, NamedVm, VmCluster, VmClusterConfig, VmClusterError, VmNodeExt,
};
pub mod errors;
#[cfg(feature = "beam")]
mod native_children;
#[cfg(feature = "beam")]
mod native_info;
mod node_dest;
mod process_effects;
#[cfg(feature = "beam")]
mod snapshot_bifs;
mod support_modules;
pub use support_modules::{
    DREAMVM_DEBUG_MODULE_BEAM, DREAMVM_MODULE_BEAM, DREAMVM_NATIVE_MODULE_BEAM,
    DREAMVM_SIM_MODULE_BEAM,
};
pub mod compat_report;
pub mod raw_gen_server;
pub mod scheduler_topology;
pub mod sdk;

pub use boot_error::{BeamBootError, BeamBootStage, BootError, BootExecError};
pub use captured_funs::{
    CallbackCtx, CallbackError, CallbackResult, CallbackScope, Fun, FunArgs, FunControl,
    IntoCallbackReturn,
};
pub use child_commands::{
    ChildCommandGuard, ChildCommandInstallError, ChildCommandPolicy, ChildCommandPolicyError,
    DREAM_COMPAT_COMMANDS, install_child_commands,
};
pub use compile::{CompileError, CompileStage};
pub use core_host::*;
#[cfg(feature = "beam")]
pub use dreamvm::{
    AuditEvent, AuditRecord, AuditSink, BoundedMemFs, CapabilityChannel, CborVecAuditSink,
    ClockEntropyProvider, CodeLoadPolicy, CoreVm as SnapshotVm, ExhaustionPolicy, IpCidr,
    IsolateBridge, IsolateBridgeError, IsolateConfig, IsolateEndpoint, IsolateExitReason,
    IsolateFuelBudget, IsolateId, IsolateMemoryQuota, IsolateMemorySnapshot, IsolateOutcome,
    IsolateSchedulerPool, PortCapability, PrevalidatedBootImage, SignedCodeVerifier,
    SnapshotCaptureError, SnapshotDecodeError, SocketProvider, VfsProvider, VirtualDuplexPipe,
    VirtualIoRealm, VirtualPipeRegistry, VirtualPortRegistry, VmProfile,
    attach_signed_beam_envelope, sign_beam_ed25519,
};
#[cfg(feature = "beam")]
pub use dreamvm_core_code::{
    ApplicationBundle, ApplicationBundleError, EmbeddedApplication, EmbeddedArchive,
    EmbeddedFileType, RuntimeArchiveError, RuntimeBundle, RuntimeBundleError, RuntimeProfile,
};
pub use dreamvm_nif::{
    BeamCohortEncode, BeamExportMismatch, BeamExportVerificationError, BeamModuleImportDeclaration,
    DecodeFailure, mfa, registered_beam_module_imports,
};
#[cfg(feature = "beam")]
pub use native_children::{
    CompiledNativeChildRegistration, NativeChildAttachment, PrepareRegisteredServiceFn,
    VmNativeChildStart, VmNativeChildren, prepare_registered_service,
};
pub use scheduler_topology::{MAX_SCHEDULERS, SchedulerTopology, SchedulerTopologyError};
pub use sdk::{
    AsyncCall, AsyncCallStep, AsyncCtx, AsyncHandleCall, AtomInternError, AtomLimit, AutoShutdown,
    BeamEnvironment, BeamEnvironmentError, BirthMonitorReceipt, BoundedEvalError, CallCons,
    CallError, Child, ChildType, DEFAULT_STACK_BYTES, DeferredCallReply, Delivery, Dest,
    DispatchTypedCalls, DownObject, EntryBudget, EvalError, Fiber, FiberApplyError, FiberCallError,
    FiberExit, FiberSendError, HandleCall, HibernateAfter, IntoNodeDest, IntoServiceInit,
    IntoStopReason, IntrospectionError, LimitError, MemoryStats, Modules, MultiCallOutcome,
    NoMessage, Node, NodeDest, NodeDestError, NodeDownReason, NodeInfo, NodeType, OsSignal,
    PidScopeError, ProcessEffectError, ProcessHandle, ProcessHome, ProcessLimit, ProcessMonitor,
    ProcessScopeError, ProcessSpec, ProcessSummary, RESOLVE_TIMEOUT, RecvTimeout,
    ReferenceMintError, RegisteredNameOwner, ReplyTo, ResolveError, RestartType, SendError,
    SerializedServiceContext, ServiceContext, ServiceInitContext, ServiceSpec, ServiceStart,
    Shutdown, ShutdownError, ShutdownOutcome, SignalStream, SignalTrap, SliceBudgetHandle,
    SlicePolicy, SlicePolicyError, SpawnError, SpecError, SupervisorChild, SupervisorChildCounts,
    SupervisorChildStartError, SupervisorChildStatus, SupervisorHandle, SupervisorOperationError,
    SupervisorSpec, SupervisorStrategy, ThreadCtx, TrapSignalError, TryRecvError, TypedAction,
    TypedCallReply, TypedGenServer, TypedHibernate, TypedImport, Vm, VmConfig, WaitError, atom,
    classify_delivery_slab, home,
};
