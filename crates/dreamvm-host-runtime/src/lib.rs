#![deny(unsafe_code)]

//! The runtime behind the `dreamvm` SDK: it starts a DREAM virtual machine,
//! runs Rust services as first-class BEAM processes beside Erlang and Elixir
//! code, and joins Erlang distribution. Applications normally depend on the `dreamvm` crate,
//! which re-exports the supported surface; this crate serves that facade, the
//! `dreamvm` command-line tool, and embedders that need its parts directly.
//!
//! `Vm` with `VmConfig` is the entry point for a running VM. The modules
//! cover the rest: Rust processes and supervision (`sdk`, `core_host`),
//! configuration files (`config`), structured logging and crash dumps
//! (`logging`), sandboxed isolates and boot images (`core_vm`, `isolate`,
//! `snapshot`), named distributed nodes (`embedded_node`), and development
//! hot reload (`dev_reload`).

extern crate self as dreamvm_host_runtime;

#[cfg(feature = "runtime-base")]
pub mod blocking;
#[cfg(all(feature = "runtime-base", feature = "beam-core"))]
mod blocking_pool_info;
#[cfg(feature = "runtime-base")]
pub mod boot_error;
#[cfg(feature = "runtime-base")]
pub mod captured_funs;
#[cfg(feature = "runtime-base")]
pub mod child_commands;
#[cfg(all(feature = "runtime-base", feature = "beam-core"))]
mod code_info;
#[cfg(feature = "runtime-base")]
pub mod compat_report;
#[cfg(feature = "runtime-base")]
pub mod compile;
#[cfg(feature = "config")]
pub mod config;
pub mod config_pins;
#[cfg(feature = "runtime-base")]
pub mod core_host;
#[cfg(feature = "beam-core")]
pub mod core_vm;
#[cfg(all(feature = "runtime-base", not(feature = "fiber")))]
mod delivery_types;
/// Interactive development listener-handoff and reload outcome helpers.
#[cfg(any(feature = "runtime-base", feature = "dev-reload"))]
pub mod dev {
    pub use crate::dev_handoff::*;
    #[cfg(feature = "runtime-base")]
    pub use dreamvm_nif::core_codec::OwnedTerm;
    pub use dreamvm_resources::{ResourceReloadAction, ServiceReloadAction};
}
#[cfg(any(feature = "runtime-base", feature = "dev-reload"))]
mod dev_handoff;
#[cfg(feature = "dev-reload")]
pub mod dev_reload;
#[cfg(all(feature = "runtime-base", feature = "tokio"))]
pub mod distribution;
#[cfg(all(feature = "runtime-base", feature = "cluster"))]
pub mod embedded_node;
#[cfg(feature = "runtime-base")]
pub mod errors;
#[cfg(feature = "runtime-base")]
mod extensions;
#[cfg(feature = "runtime-base")]
pub use dreamvm_core_heap::quota::IsolateMemorySnapshot;
#[cfg(feature = "runtime-base")]
pub use extensions::{ExtensionInitCtx, ExtensionInitError};
/// BEAM `-behaviour(dreamvm_grain)` and Elixir `DreamVM.Grain` actor runtime.
///
/// stability: experimental
#[cfg(all(feature = "beam-core", feature = "grains"))]
pub mod grain_beam;
/// Durable, location-transparent virtual actor (`GrainHost`) runtime and SDK bindings.
///
/// stability: experimental
#[cfg(feature = "grains")]
pub mod grain_host;
#[cfg(feature = "beam-core")]
pub mod isolate;
#[cfg(feature = "logging")]
pub mod logging;
#[cfg(all(feature = "runtime-base", feature = "beam-core"))]
mod native_children;
#[cfg(feature = "runtime-base")]
mod node_dest;
#[cfg(feature = "runtime-base")]
mod oneshot;
#[cfg(feature = "runtime-base")]
mod process_effects;
#[cfg(feature = "runtime-base")]
pub mod raw_gen_server;
#[cfg(feature = "beam-core")]
pub mod reentrant_bif;
#[cfg(feature = "beam-core")]
pub mod runtime_bundle;
#[cfg(feature = "runtime-base")]
pub mod scheduler_topology;
#[cfg(feature = "beam-core")]
pub mod script_sandbox;
#[cfg(feature = "runtime-base")]
pub mod sdk;
#[cfg(feature = "runtime-base")]
#[doc(hidden)]
pub use sdk::internal_seams;
#[cfg(feature = "beam-core")]
pub mod snapshot;
#[cfg(all(feature = "runtime-base", feature = "beam-core"))]
mod snapshot_bifs;
#[cfg(feature = "runtime-base")]
mod support_modules;
pub mod time;
pub mod toolchain_discovery;

#[cfg(feature = "runtime-base")]
pub(crate) mod fiber_types {
    #[cfg(not(feature = "fiber"))]
    pub use crate::delivery_types::*;
    #[cfg(feature = "fiber")]
    pub use dreamvm_fiber::*;
}

#[cfg(feature = "runtime-base")]
pub use boot_error::{BeamBootError, BeamBootStage, BootError, BootExecError};
#[cfg(feature = "runtime-base")]
pub use captured_funs::{
    CallbackCtx, CallbackError, CallbackResult, CallbackScope, Fun, FunArgs, FunControl,
    IntoCallbackReturn,
};
#[cfg(feature = "runtime-base")]
pub use child_commands::{
    ChildCommandGuard, ChildCommandInstallError, ChildCommandPolicy, ChildCommandPolicyError,
    DREAM_COMPAT_COMMANDS, install_child_commands,
};
#[cfg(feature = "runtime-base")]
pub use compile::{CompileError, CompileStage};
pub use config_pins::{
    PINNED_ERTS_VERSION, PINNED_OTP_VERSION, compiled_emulator_type, pinned_erts_version,
    pinned_otp_version,
};
#[cfg(feature = "beam-core")]
pub use core_host::{AttachedVm, CoreSimVm};
#[cfg(feature = "runtime-base")]
pub use core_host::{
    CoreAsyncCtx, CoreBirthMonitorReceipt, CoreBootError, CoreBoundaryOutcome, CoreCallFuture,
    CoreCallReply, CoreCastAction, CoreDeferredReply, CoreFiberCoroutine, CoreFiberCtx,
    CoreFiberStep, CoreNode, CoreProcessHandle, CoreProcessSpec, CoreRecvTimeoutError,
    CoreRegisterError, CoreScopeError, CoreServiceCtx, CoreServiceInitCtx, CoreShutdownOutcome,
    CoreSpawnError, CoreThreadCtx, CoreTypedService, CoreVm, CoreVmBuilder, CoreVmConfig,
    DEFAULT_SLICE_REDUCTIONS, GenCallFrom, NativeActorPool, NativeCompletedRecord,
    core_host_decode_gen_reply_probe, core_host_encode_gen_call_probe, decode_from_detached,
    encode_to_detached,
};
#[cfg(feature = "beam-core")]
pub use core_host::{decode_from_detached_for_node, encode_to_detached_for_node};
#[cfg(feature = "beam-core")]
pub use core_vm::{
    BoundedRunError, CoreJitBackend, ExecOutcome, IsolateBootError, VmIsolate, VmIsolateBuilder,
    VmIsolateConfig, VmIsolateShutdownOutcome, boot_support_modules_fingerprint,
    retain_core_bif_registrations,
};
#[cfg(feature = "beam-core")]
pub use dreamvm_core_code::{
    ApplicationBundle, ApplicationBundleError, CodePath, EmbeddedApplication, EmbeddedArchive,
    EmbeddedFileType, RuntimeArchiveError, RuntimeBundleError, RuntimeProfile,
};
#[doc(hidden)]
#[cfg(feature = "beam-core")]
pub use dreamvm_core_exec::sim_cluster_multi::{
    MultiNodeRunSummary, MultiNodeSimCluster, SimNetFabric,
};
#[cfg(feature = "aot")]
use dreamvm_core_jit as _;
#[cfg(feature = "runtime-base")]
pub use dreamvm_nif::{
    BeamExportMismatch, BeamExportVerificationError, BeamModuleImportDeclaration, DecodeFailure,
    EvalArgs, mfa, registered_beam_module_imports,
};
#[cfg(all(feature = "runtime-base", feature = "cluster"))]
pub use embedded_node::{
    NamedNodeConfig, NamedNodeError, NamedVm, VmCluster, VmClusterConfig, VmClusterError, VmNodeExt,
};
#[cfg(all(feature = "beam-core", feature = "crypto"))]
pub use isolate::sign_beam_ed25519;
#[cfg(feature = "beam-core")]
pub use isolate::{
    AuditEvent, AuditRecord, AuditSink, BoundedMemFs, CborVecAuditSink, ClockEntropyProvider,
    CodeLoadPolicy, ExhaustionPolicy, IpCidr, IsolateBridge, IsolateBridgeError, IsolateConfig,
    IsolateEndpoint, IsolateEvalError, IsolateExitReason, IsolateFuelBudget, IsolateId,
    IsolateMemoryQuota, IsolateOutcome, IsolateSchedulerPool, PortCapability, SignedCodeVerifier,
    SocketProvider, TypedIsolateOutcome, VfsProvider, VirtualDuplexPipe, VirtualIoRealm,
    VirtualPipeRegistry, VirtualPortRegistry, VmProfile, attach_signed_beam_envelope,
};
#[cfg(all(feature = "runtime-base", feature = "beam-core"))]
pub use native_children::{
    CompiledNativeChildRegistration, NativeChildAttachment, PrepareRegisteredServiceFn,
    PrepareServiceError, VmNativeChildStart, VmNativeChildren, prepare_registered_service,
};
#[cfg(feature = "beam-core")]
pub use runtime_bundle::RuntimeBundle;
#[cfg(feature = "runtime-base")]
pub use scheduler_topology::{MAX_SCHEDULERS, SchedulerTopology, SchedulerTopologyError};
#[cfg(all(feature = "runtime-base", feature = "fiber"))]
pub use sdk::Fiber;
#[cfg(all(feature = "runtime-base", feature = "tokio"))]
pub use sdk::SignalStream;
#[cfg(feature = "runtime-base")]
pub use sdk::{
    AsyncCall, AsyncCtx, AsyncHandleCall, AtomInternError, AtomLimit, AutoShutdown,
    BeamEnvironment, BeamEnvironmentError, BirthMonitorReceipt, BoundedEvalError, CallError, Child,
    ChildType, ConfigError, DEFAULT_STACK_BYTES, DeferredCallReply, Delivery, DownObject,
    EntryBudget, EvalError, FiberApplyError, FiberCallError, FiberSendError, HandleCall,
    HibernateAfter, InitExpired, IntoAtomName, IntoNodeDest, IntoServiceInit, IntoStopReason,
    IntrospectionError, LimitError, MemoryStats, Modules, MultiCallOutcome, NoMessage, Node,
    NodeDest, NodeDestError, NodeDownReason, NodeInfo, NodeType, OnceServiceOptions, OsSignal,
    PidScopeError, ProcessDest, ProcessEffectError, ProcessExit, ProcessHandle, ProcessHome,
    ProcessLimit, ProcessMonitor, ProcessScopeError, ProcessSpec, ProcessSummary, RESOLVE_TIMEOUT,
    RawServiceBuilder, RecvTimeout, ReferenceMintError, RegisteredNameOwner, ReplyTo, ResolveError,
    RestartType, SendError, SerializedServiceContext, ServiceBuilder, ServiceContext,
    ServiceInitContext, ServiceSpec, Shutdown, ShutdownError, ShutdownOutcome, SignalTrap,
    SliceBudgetHandle, SlicePolicy, SlicePolicyError, SpawnError, SpecError, SupervisorChild,
    SupervisorChildCounts, SupervisorChildStartError, SupervisorChildStatus, SupervisorHandle,
    SupervisorOperationError, SupervisorSpec, SupervisorStrategy, ThreadCtx, TrapSignalError,
    TryRecvError, TypedAction, TypedCallReply, TypedGenServer, TypedHibernate, TypedImport, Vm,
    VmConfig, VmRunError, WaitError, atom, classify_delivery_slab, home,
};
#[cfg(feature = "runtime-base")]
#[doc(hidden)]
pub use sdk::{
    AsyncCallStep, CallCons, CallRequestTags, Dest, DispatchTypedCalls, unique_call_tags,
};
#[cfg(feature = "beam-core")]
pub use snapshot::{
    PrevalidatedBootImage, SNAPSHOT_FORMAT_VERSION, SnapshotCaptureError, SnapshotDecodeError,
};
#[cfg(feature = "runtime-base")]
pub use support_modules::{
    DREAMVM_DEBUG_MODULE_BEAM, DREAMVM_GRAIN_MODULE_BEAM, DREAMVM_MODULE_BEAM,
    DREAMVM_NATIVE_MODULE_BEAM, DREAMVM_SIM_MODULE_BEAM, ELIXIR_DREAMVM_GRAIN_BEAM,
};
#[cfg(feature = "beam-core")]
pub use support_modules::{
    ELIXIR_SUPPORT_MODULES, RUNNER_SUPPORT_MODULES, add_elixir_support_path,
};

/// This crate's unit-test binary must link the crate once. A dev-dependency that depends
/// on this crate (as `dreamvm-test` does with its `runtime` feature, which a workspace
/// build turns on) would link its ordinary build beside the test build: every BIF would
/// then be registered twice and could dispatch into the copy whose state no test set up.
/// Unit tests here take toolchain helpers from `dreamvm-test-toolchain` and fixtures from
/// `dreamvm-test-support`, neither of which depends on the VM.
#[cfg(all(test, feature = "beam-core"))]
mod single_link_tests {
    use std::collections::HashMap;

    use dreamvm_core_bif::registry::CoreBifRegistration;

    #[test]
    fn the_unit_test_binary_links_this_crate_once() {
        let mut seen: HashMap<(&str, &str, u32), usize> = HashMap::new();
        for reg in inventory::iter::<CoreBifRegistration> {
            if reg.native_impl == env!("CARGO_PKG_NAME") {
                *seen
                    .entry((reg.module, reg.function, reg.arity))
                    .or_default() += 1;
            }
        }
        // `#[bif]` functions and hand-written registrations alike.
        #[cfg(feature = "grains")]
        let expected = vec![
            ("__dreamvm_host", "__bif_register_type__", 3),
            ("dreamvm", "snapshot", 1),
            ("dreamvm", "top", 0),
            ("__dreamvm_host", "start_native_child", 6),
        ];
        #[cfg(not(feature = "grains"))]
        let expected = vec![
            ("dreamvm", "snapshot", 1),
            ("dreamvm", "top", 0),
            ("__dreamvm_host", "start_native_child", 6),
        ];
        for mfa in expected {
            assert_eq!(seen.get(&mfa), Some(&1), "{mfa:?} registered once");
        }
        let twice: Vec<_> = seen.iter().filter(|(_, n)| **n > 1).collect();
        assert!(
            twice.is_empty(),
            "BIFs registered by two copies of this crate: {twice:?}"
        );
    }
}
