//! Runtime composition for Rust processes hosted by DREAM.
//!
//! This crate connects native process homes and erly host behaviours to the
//! scheduler. Application code normally uses the curated `dreamvm-native`
//! facade instead.
//!
//! Runtime integrations that depend on this crate directly use [`Vm`] to
//! own a local runtime and [`Node`] for off-VM access:
//!
//! ```no_run
//! use dreamvm_host_runtime::{Vm, VmConfig, ShutdownOutcome};
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let vm = Vm::start_blocking(VmConfig::new())?;
//!     let node = vm.node().clone();
//!     // Spawn native processes or make VM calls through `node`.
//!     drop(node);
//!     assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
//!     Ok(())
//! }
//! ```
//!
//! The `native-processes` feature provides local embedding, `Node`, typed and
//! raw gen servers, supervision, and the async, thread, and fiber process homes.
//! The default `beam` feature is additive: it adds eval, runtime bundles, code
//! and application resources, ETS, distribution-facing hosts, and native child
//! registration reachable from BEAM code.
//!
//! Mutable process state remains scheduler-owned. Off-scheduler tasks submit
//! effects over bounded channels and use explicit query channels for the small
//! set of authoritative reads they need.

#![forbid(unsafe_code)]

#[cfg(not(any(feature = "native-processes", feature = "beam")))]
compile_error!("enable either the `native-processes` feature or the additive `beam` feature");

// Registration macros expand through `$crate`, so downstream SDK users do not
// need to depend on inventory themselves.
#[doc(hidden)]
#[cfg(feature = "beam")]
pub use inventory;

#[doc(hidden)]
pub mod blocking;
mod boot_error;
#[cfg(feature = "beam")]
mod child_commands;
#[cfg(feature = "beam")]
mod code_host;
#[cfg(feature = "beam")]
mod command;
#[cfg(feature = "beam")]
mod embed;
#[cfg(not(feature = "beam"))]
#[path = "native_embed.rs"]
mod embed;
#[cfg(feature = "beam")]
mod erpc_host;
#[cfg(feature = "beam")]
mod error;
#[cfg(feature = "beam")]
mod file_host;
mod gen_server_host;
mod gen_supervisor_host;
#[cfg(feature = "beam")]
mod global_host;
#[cfg(feature = "beam")]
mod handle;
mod hibernate;
#[cfg(feature = "beam")]
mod io_host;
#[cfg(feature = "beam")]
mod native_spawn_host;
#[cfg(feature = "beam")]
mod native_validation;
#[cfg(feature = "beam")]
mod net_kernel_host;
mod node;
#[cfg(feature = "beam")]
mod os_mon_host;
mod process_tier;
pub mod raw_gen_server;
#[doc(hidden)]
pub mod runtime_assembly;
mod scheduler_runtime;
#[cfg(feature = "beam")]
mod scheduler_topology;
mod service_spec;
mod service_start;
mod supervise;
mod supervisor_spec;
#[cfg(feature = "beam")]
mod task;
mod typed_gen_server;

/// Process-home marker payloads inferred by [`ProcessSpec`] constructors.
///
/// These types have a public path so compiler diagnostics never expose a
/// private implementation module. Authors normally do not name them.
#[doc(hidden)]
pub mod home {
    /// A process backed by a Tokio task.
    pub struct AsyncTask {
        pub(crate) body: crate::process_tier::AsyncBody,
    }

    /// A process backed by a bounded-pool OS thread.
    pub struct Thread {
        pub(crate) body: crate::process_tier::ThreadBody,
    }

    /// A process backed by a VM-owned stackful fiber.
    pub struct Fiber {
        pub(crate) body: crate::process_tier::FiberBody,
        pub(crate) stack_bytes: Option<usize>,
    }
}

// The code_server query host and its boot installer.
#[cfg(feature = "beam")]
pub use child_commands::{
    ChildCommandGuard, ChildCommandInstallError, ChildCommandPolicy, ChildCommandPolicyError,
    DREAM_COMPAT_COMMANDS, install_child_commands,
};
#[cfg(feature = "beam")]
pub use code_host::{CodeHostInbound, SupervisedCodeHost, install_code_host};
#[cfg(feature = "beam")]
pub use command::{HostCommand, HostEvent, PgOutbound};
// The erpc spawn-request host. `ErpcCall` is the decoded
// `erpc:execute_call/4` request received by the async handler.
#[cfg(feature = "beam")]
pub use erpc_host::{
    ErpcCall, ErpcHostHandle, ErpcHostInbound, SupervisedErpcHost, install_erpc_host,
};
#[cfg(feature = "beam")]
pub use error::HostRuntimeError;
#[cfg(feature = "beam")]
pub use file_host::{
    FileDeviceDriver, FileHostInbound, SubstrateWiring, SupervisedFileHost, install_file_server_2,
};
/// Scheduler-side channels and shared tables used to start a native host.
#[cfg(not(feature = "beam"))]
pub struct SubstrateWiring {
    /// Trusted native-host effect lane.
    pub host_op_tx: dreamvm_node_substrate::HostOpSender,
    /// VM-scoped pid generator.
    pub pid_gen: std::sync::Arc<dreamvm_process::PidGenerator>,
    /// VM-scoped atom table.
    pub atom_table: std::sync::Arc<dreamvm_atom_table::AtomTable>,
    /// Optional authoritative process-query lane.
    pub query_tx: Option<std::sync::mpsc::Sender<dreamvm_node_substrate::SubstrateQuery>>,
}
// Scheduler-level service assembly. Application code starts services through
// Node; the free functions remain public only for macro expansion and focused
// runtime integration tests.
#[doc(hidden)]
pub use gen_server_host::{SupervisedGenServer, spawn_gen_server, spawn_hibernating_gen_server};
pub use hibernate::HibernateAfter;
// Native child registration reached by `dreamvm:spawn_native/2,3`.
#[cfg(feature = "beam")]
pub use native_spawn_host::{
    NativeChildFactory, NativeChildStart, NativeChildStartError, NativeChildType, NativeFiber,
    SchedulerNativeSpawner, install_native_spawner, raw_native_gen_server_init, spawn_native_fiber,
};
#[doc(hidden)]
#[cfg(feature = "beam")]
pub use native_validation::{NativeBootReport, validate_native_registrations};
// The fiber-tier author surface. `NativeFiber::run` names `Fiber` in its own
// signature, so a native crate cannot implement the trait without it -- re-export
// rather than force every consumer to carry a `dreamvm-fiber` edge. (Fiber's
// `RecvTimeout` is deliberately NOT re-exported: `process_tier`'s same-named type
// is the channel-tier one, which also carries a `Closed` arm.)
pub use dreamvm_atom_table::{AtomLimit, AtomLimitError, AtomTableError};
pub use dreamvm_fiber::{Fiber, Timeout};
pub use dreamvm_process::{
    DistributedSpawnCleanupLimit, DistributedSpawnCleanupLimitError, PendingWorkLimit,
    PendingWorkLimitError, PendingWorkLimits, ProcessLimit, ProcessLimitError,
};
// Re-exported for `register_native_gen_server!`'s expansion (the macro names it
// through `$crate`, so a downstream native crate needs no `dreamvm-sched` edge).
pub use dreamvm_sched::ChildSpawnError;
// The pillar-3 virtual-time test surface (freeze/advance/unfreeze). Capability
// is granted at VM construction; a production VM never yields a `TestClock`.
#[cfg(feature = "beam")]
pub use dreamvm_sched::{ClockCapabilityError, TestClock};
// Typed services use the codec while retaining the raw gen_server lifecycle and
// wire protocol.
#[doc(hidden)]
#[cfg(feature = "beam")]
pub use typed_gen_server::spawn_registered_typed_gen_server;
#[doc(hidden)]
pub use typed_gen_server::spawn_typed_gen_server;
pub use typed_gen_server::{
    CallCons, CallSet, CastReply, HandleCall, InfoReply, NoMessage, ServiceContext, TypedAction,
    TypedCallDispatch, TypedCallReply, TypedDeferredReply, TypedGenServer, TypedHibernate,
    TypedReplyContext,
};
// Run an OTP-style supervisor tree over Rust services.
pub use gen_supervisor_host::{
    ChildFactory, StartedChild, SupervisedChildSpec, SupervisedSupervisor, spawn_supervisor,
};
// Rust supervision builders plus the shared OTP child-spec vocabulary.
pub use erly_supervisor_host_core::{AutoShutdown, ChildType, Modules, RestartType};
pub use service_spec::{IntoServiceInit, ServiceSpec};
pub use service_start::ServiceStart;
pub use supervisor_spec::{
    Child, Shutdown, SpecError, SupervisorChildStartError, SupervisorOperationError,
    SupervisorSpec, SupervisorStartError, SupervisorStrategy,
};
// The local global_name_server registry host.
#[cfg(feature = "beam")]
pub use global_host::{GlobalHostInbound, SupervisedGlobalHost, install_global_host};
#[cfg(feature = "beam")]
pub use handle::{PgHostEvents, PgHostHandle, PgOutboundEvents, SupervisedPgHost};
#[cfg(feature = "beam")]
pub use io_host::{DiscardSink, IoHostInbound, SupervisedIoHost, install_io_host};
// The net_kernel host. Node event sentinels live in dreamvm-node-substrate so
// the scheduler producer and this host share one contract.
pub use boot_error::{BeamBootError, BeamBootStage, BootError};
#[doc(hidden)]
pub use scheduler_runtime::SchedulerRuntime;
pub use scheduler_runtime::{
    DEFAULT_SHUTDOWN_TIMEOUT, SchedulerRuntimeError, SchedulerRuntimeService,
    SchedulerRuntimeStartError, ShutdownError, ShutdownOutcome,
};
#[cfg(feature = "beam")]
pub use scheduler_topology::{MAX_SCHEDULERS, SchedulerTopology, SchedulerTopologyError};
// Public embedding surface.
#[cfg(feature = "beam")]
pub use embed::{
    AppKeysLoadError, ApplicationBundle, ApplicationBundleError, BeamEnvironment,
    BeamEnvironmentError, BootExecError, BootScriptError, EmbeddedApplication, NativeImportTargets,
    RuntimeArchiveError, RuntimeBundle, RuntimeBundleError, RuntimeProfile, Vm, VmConfig,
};
#[cfg(not(feature = "beam"))]
pub use embed::{Vm, VmConfig};
#[cfg(feature = "beam")]
pub use net_kernel_host::{NetKernelHostInbound, SupervisedNetKernelHost, install_net_kernel_host};
#[cfg(feature = "beam")]
pub use node::CompileError;
pub use node::{
    AtomInternError, CallError, DetachedReplyError, EvalError, IntoNodeDest, IntrospectionError,
    MultiCallOutcome, Node, NodeDest, NodeDestError, ProcessHandle, ProcessHome,
    RegisteredNameOwner, ResolveError, SendError, SpawnError, SupervisorChild,
    SupervisorChildCounts, SupervisorChildStatus, SupervisorHandle, WaitError,
};
// Async and bounded-thread process homes.
pub use process_tier::{
    AsyncCtx, DEFAULT_THREAD_CEILING, ExitReasonExt, ProcessSpec, RecvTimeout, ThreadCtx,
    ThreadTierPool, TryRecvError,
};
// Re-export the process `ExitReason` a tier body returns (`Result<(), ExitReason>`),
// so authors reach it (and `ExitReasonExt`'s ergonomic constructors) from here.
pub use dreamvm_messaging::{ProcessEffectError, ProcessMonitor};
pub use dreamvm_process::ExitReason;
// Re-export the io sink trait + decoded request enum so consumers can supply a
// device backend. `IoSink` is the renderer the io device hands
// each decoded `IoRequest` to.
#[cfg(feature = "beam")]
pub use erly_io_host_core::{IoRequest, IoSink};

#[cfg(all(test, feature = "beam"))]
mod tests;
