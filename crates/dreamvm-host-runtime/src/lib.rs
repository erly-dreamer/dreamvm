#![forbid(unsafe_code)]

//! Runtime integration for embedding DREAM and hosting Rust services and
//! receive-loop processes (`async_task`, `thread`, `fiber`, `TypedGenServer`,
//! and OTP supervision) as first-class BEAM actors.

pub mod blocking;
pub mod boot_error;
pub mod child_commands;
pub mod core_host;
pub mod errors;
#[cfg(feature = "beam")]
mod native_children;
#[cfg(feature = "beam")]
pub mod raw_gen_server;
pub mod scheduler_topology;
pub mod sdk;

pub use boot_error::{BeamBootError, BeamBootStage, BootError};
pub use child_commands::{
    ChildCommandGuard, ChildCommandInstallError, ChildCommandPolicy, ChildCommandPolicyError,
    DREAM_COMPAT_COMMANDS, install_child_commands,
};
pub use core_host::*;
#[cfg(feature = "beam")]
pub use dreamvm_core_code::{
    ApplicationBundle, ApplicationBundleError, EmbeddedApplication, EmbeddedArchive,
    EmbeddedFileType, RuntimeArchiveError, RuntimeBundle, RuntimeBundleError, RuntimeProfile,
};
#[cfg(feature = "beam")]
pub use native_children::{
    CompiledNativeChildRegistration, DREAMVM_MODULE_BEAM, NativeChildAttachment,
    PrepareRegisteredServiceFn, VmNativeChildStart, VmNativeChildren, prepare_registered_service,
};
pub use scheduler_topology::{MAX_SCHEDULERS, SchedulerTopology, SchedulerTopologyError};
pub use sdk::{
    AsyncCtx, AutoShutdown, BeamEnvironment, BeamEnvironmentError, CallCons, Child, ChildType,
    DEFAULT_STACK_BYTES, Delivery, Dest, DispatchTypedCalls, DownObject, EvalError, Fiber,
    FiberApplyError, FiberCallError, FiberExit, FiberSendError, HandleCall, HibernateAfter,
    IntoServiceInit, IntoStopReason, IntrospectionError, MemoryStats, Modules, NoMessage, Node,
    ProcessHandle, ProcessHome, ProcessSpec, ProcessSummary, RecvTimeout, RegisteredNameOwner,
    ReplyTo, RestartType, ServiceContext, ServiceInitContext, ServiceSpec, ServiceStart, Shutdown,
    ShutdownError, ShutdownOutcome, SpawnError, SupervisorChild, SupervisorChildCounts,
    SupervisorChildStartError, SupervisorChildStatus, SupervisorHandle, SupervisorOperationError,
    SupervisorSpec, SupervisorStartError, SupervisorStrategy, ThreadCtx, TypedAction,
    TypedCallReply, TypedGenServer, TypedHibernate, Vm, VmConfig, atom, classify_delivery_slab,
    home,
};
