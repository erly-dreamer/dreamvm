//! Runtime composition for Rust processes hosted by DREAM.
//!
//! This crate connects native process homes and erly host behaviours to the
//! scheduler. Application code normally uses the curated `dreamvm-native`
//! facade instead.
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
mod ets_table;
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
mod process_tier;
mod scheduler_runtime;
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
    /// A Tokio task process (Home 3).
    pub struct AsyncTask {
        pub(crate) body: crate::process_tier::AsyncBody,
    }

    /// A bounded-pool OS thread process (Home 4).
    pub struct Thread {
        pub(crate) body: crate::process_tier::ThreadBody,
    }

    /// A VM-owned stackful fiber process (Home 2).
    pub struct Fiber {
        pub(crate) body: crate::process_tier::FiberBody,
        pub(crate) stack_bytes: Option<usize>,
    }
}

// ADR 0015 C7: the code_server query host. `install_code_host` is the K-C C-4
// 4-step boot installer (bare-VM path only; no-collide guard at the daemon call
// site). The struct exports are for the existing round-trip test.
#[cfg(feature = "beam")]
pub use code_host::{CodeHostInbound, SupervisedCodeHost, install_code_host};
#[cfg(feature = "beam")]
pub use command::{HostCommand, HostEvent, PgOutbound};
// ADR 0015 C9: the erpc spawn-request host. `ErpcCall` is the decoded
// `erpc:execute_call/4` the consumer's async handler receives; `ErpcHostHandle`
// is the producer the scheduler dist drain (follow-on) forwards inbound erpc
// spawn requests onto.
#[cfg(feature = "beam")]
pub use erpc_host::{
    ErpcCall, ErpcHostHandle, ErpcHostInbound, SupervisedErpcHost, install_erpc_host,
};
#[cfg(feature = "beam")]
pub use error::HostRuntimeError;
// v0.8 C6: the typed ETS table facade (codec over the bare-Term registry).
#[cfg(feature = "beam")]
pub use ets_table::{TypedTable, TypedTableError};
#[cfg(feature = "beam")]
pub use file_host::{
    FileDeviceDriver, FileHostInbound, SubstrateWiring, SupervisedFileHost, install_file_server_2,
};
/// Scheduler-side channels and shared tables used to start a native host.
#[cfg(not(feature = "beam"))]
pub struct SubstrateWiring {
    /// Trusted native-host effect lane.
    pub host_op_tx: std::sync::mpsc::Sender<dreamvm_node_substrate::HostOp>,
    /// VM-scoped pid generator.
    pub pid_gen: std::sync::Arc<dreamvm_process::PidGenerator>,
    /// VM-scoped atom table.
    pub atom_table: std::sync::Arc<dreamvm_atom_table::AtomTable>,
    /// Optional authoritative process-query lane.
    pub query_tx: Option<std::sync::mpsc::Sender<dreamvm_node_substrate::SubstrateQuery>>,
}
// v0.8 C1: the default service home -- spawn any `erly-genserver-core`
// `GenServer` as a supervised DREAM service reachable by BEAM `gen_server:call`.
pub use gen_server_host::{SupervisedGenServer, spawn_gen_server, spawn_hibernating_gen_server};
pub use hibernate::{Hibernate, HibernateAfter};
// The reachability unblock (v0.8): the child-type registry + the daemon's
// spawn seam that `dreamvm:spawn_native/2,3` reaches through `Env`.
#[cfg(feature = "beam")]
pub use native_spawn_host::{
    NativeChildFactory, NativeChildStart, NativeChildType, NativeFiber, SchedulerNativeSpawner,
    install_native_spawner, spawn_native_fiber,
};
#[doc(hidden)]
#[cfg(feature = "beam")]
pub use native_validation::{NativeBootReport, validate_native_registrations};
// The fiber-tier author surface. `NativeFiber::run` names `Fiber` in its own
// signature, so a native crate cannot implement the trait without it -- re-export
// rather than force every consumer to carry a `dreamvm-fiber` edge. (Fiber's
// `RecvTimeout` is deliberately NOT re-exported: `process_tier`'s same-named type
// is the channel-tier one, which also carries a `Closed` arm.)
pub use dreamvm_fiber::{Deadline, Fiber};
// Re-exported for `register_native_gen_server!`'s expansion (the macro names it
// through `$crate`, so a downstream native crate needs no `dreamvm-sched` edge).
pub use dreamvm_sched::ChildSpawnError;
// Typed services use the codec while retaining the raw gen_server lifecycle and
// wire protocol.
pub use typed_gen_server::{
    CallCons, CallSet, CastReply, HandleCall, InfoReply, NoMessage, TypedAction, TypedCallReply,
    TypedGenServer, spawn_registered_typed_gen_server, spawn_typed_gen_server,
};
// v0.8 C1 (supervisor half): run an OTP supervisor tree over Rust gen_server
// services via the scheduler child-spawn seam.
pub use gen_supervisor_host::{
    ChildFactory, StartedChild, SupervisedChildSpec, SupervisedSupervisor, spawn_supervisor,
};
// v0.8 C1b: supervision-tree authoring sugar over the C1 machinery. The
// `SupervisorSpec` builder + `Child` kinds, plus the OTP spec vocabulary
// re-exported from `erly-supervisor-host-core` so the surface is self-contained
// (curated into the C3b SDK prelude later).
pub use erly_supervisor_host_core::{
    AutoShutdown, ChildType, Modules, RestartStrategy, RestartType, Shutdown,
};
#[cfg(feature = "beam")]
pub use supervisor_spec::BeamMfa;
pub use supervisor_spec::{Child, SpecError, SupervisorSpec};
// ADR 0015 C10: the global_name_server local-registry host. `install_global_host`
// is the K-C C-4 boot installer with the query hatch wired for the
// dead-pid-frees-the-name liveness gate.
#[cfg(feature = "beam")]
pub use global_host::{GlobalHostInbound, SupervisedGlobalHost, install_global_host};
#[cfg(feature = "beam")]
pub use handle::{PgHostEvents, PgHostHandle, PgOutboundEvents, SupervisedPgHost};
#[cfg(feature = "beam")]
pub use io_host::{DiscardSink, IoHostInbound, SupervisedIoHost, install_io_host};
// ADR 0015 C11: the net_kernel host. `install_net_kernel_host` is the K-C C-4
// boot installer. The nodeup/nodedown forwarding sentinels the scheduler's
// `forward_node_event_to_net_kernel` producer must match live on the seam crate
// (`dreamvm_node_substrate::NODEUP_FORWARD_SENTINEL` / `NODEDOWN_FORWARD_SENTINEL`)
// so both sides share one contract.
#[doc(hidden)]
pub use scheduler_runtime::SchedulerRuntime;
pub use scheduler_runtime::{DEFAULT_SHUTDOWN_TIMEOUT, ShutdownOutcome};
// Embedded mode (v0.8 E7): the public embedding surface -- DREAM as a crate a
// Rust binary links, the way SQLite links into an app (14-embedding.md).
pub use dreamvm_node_substrate::EvalDispatchError;
#[cfg(feature = "beam")]
pub use embed::{
    ApplicationBundle, ApplicationBundleError, BeamEnvironment, BeamEnvironmentError, BootError,
    Dream, DreamConfig, EmbeddedApplication, RuntimeArchiveError, RuntimeBundle,
    RuntimeBundleError, RuntimeProfile,
};
#[cfg(not(feature = "beam"))]
pub use embed::{BootError, Dream, DreamConfig};
#[cfg(feature = "beam")]
pub use net_kernel_host::{NetKernelHostInbound, SupervisedNetKernelHost, install_net_kernel_host};
#[cfg(feature = "beam")]
pub use node::EvalError;
pub use node::{
    CallError, IntoNodeDest, IntrospectionError, Node, NodeDest, NodeDestError, ProcessHandle,
    ProcessHome, ResolveError, SendError, SpawnError, SpawnProcessError,
};
// v0.8 D1/D2: the async + thread process tiers (Home 3 / Home 4). A native
// closure that IS a pid, waiting on its mailbox off the VM's suspend seam.
pub use process_tier::{
    AsyncCtx, DEFAULT_THREAD_CEILING, ExitReasonExt, ProcessSpec, RecvTimeout,
    SupervisedProcessHome, ThreadCtx, ThreadTierPool,
};
// Re-export the process `ExitReason` a tier body returns (`Result<(), ExitReason>`),
// so authors reach it (and `ExitReasonExt`'s ergonomic constructors) from here.
pub use dreamvm_process::ExitReason;
// Re-export the io sink trait + decoded request enum so consumers can supply a
// device backend (ADR 0015 C8). `IoSink` is the renderer the io device hands
// each decoded `IoRequest` to.
#[cfg(feature = "beam")]
pub use erly_io_host_core::{IoRequest, IoSink};

#[cfg(all(test, feature = "beam"))]
mod tests;
