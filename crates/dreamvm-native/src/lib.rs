//! Rust SDK for embedding DREAM and running Rust services as BEAM processes.
//!
//! Most applications depend only on this crate. [`prelude`] contains the common
//! protocol, service, process, and VM types; named modules contain specialized
//! APIs such as resources, raw ETF callbacks, typed BEAM imports, and runtime
//! bundles.
//!
//! ## Start a VM
//!
//! A VM with no configured code path can run native Rust processes:
//!
//! ```no_run
//! use dreamvm_native::prelude::*;
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let vm = Vm::start_blocking(VmConfig::new())?;
//!     assert_eq!(vm.node().name().as_str(), "nonode@nohost");
//!     assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
//!     Ok(())
//! }
//! ```
//!
//! [`VmConfig::new`](crate::embed::VmConfig::new) starts with an empty
//! BEAM code path even when the `beam` Cargo feature is enabled. Add a
//! `RuntimeBundle` or filesystem library directories when the VM should load
//! Erlang, Elixir, Gleam, or application modules.
//!
//! ## Define a typed service
//!
//! Typed requests let Rust callers and BEAM code share the same protocol:
//!
//! ```no_run
//! use dreamvm_native::prelude::*;
//!
//! #[derive(Clone, Encode, Decode, Request)]
//! #[term(tuple)]
//! #[reply(i64)]
//! struct Add {
//!     left: i64,
//!     right: i64,
//! }
//!
//! struct Calculator;
//!
//! impl TypedGenServer for Calculator {
//!     type Calls = Add;
//!     type Cast = NoMessage;
//!     type Info = NoMessage;
//! }
//!
//! impl HandleCall<Add> for Calculator {
//!     fn handle_call(
//!         &mut self,
//!         request: Add,
//!         _context: &mut ServiceContext<'_>,
//!     ) -> TypedCallReply<i64, Self> {
//!         TypedCallReply::Reply(request.left + request.right)
//!     }
//! }
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let vm = Vm::start_blocking(VmConfig::new())?;
//!     let calculator = vm
//!         .node()
//!         .spawn_service_blocking(ServiceSpec::typed(|| Calculator))?;
//!     assert_eq!(
//!         calculator.call_blocking(
//!             Add { left: 20, right: 22 },
//!             std::time::Duration::from_secs(2),
//!         )?,
//!         42,
//!     );
//!     assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
//!     Ok(())
//! }
//! ```
//!
//! [`Request`](crate::messaging::Request) associates the request term with its
//! reply type. A [`Node`](crate::process::Node), a native service, or Erlang and
//! Elixir code can all use that term protocol. Typed callbacks are synchronous;
//! keep them short and use
//! [`TypedCallReply::defer`](crate::process::TypedCallReply::defer) when
//! preparing a reply requires asynchronous work.
//!
//! ## Choose an API
//!
//! - [`codec`] converts Rust values to and from BEAM terms. Use
//!   [`Bytes`](crate::codec::Bytes) for binaries; `Vec<u8>` encodes as a BEAM
//!   list.
//! - [`messaging`] provides typed requests, destinations, deliveries, and reply
//!   capabilities.
//! - [`process`] provides typed and ETF-level services, supervision, and async,
//!   scheduler-fiber, and bounded OS-thread process homes.
//! - [`embed`] runs DREAM inside a Rust program.
//! - [`resources`] stores shared Rust state behind BEAM resource handles.
//! - [`introspection`] reads process and memory information.
//!
//! With the default `beam` feature, the `bif` and `imports` modules add
//! BEAM-facing authoring APIs.
//!
//! Use [`process::TypedGenServer`] for request/reply services. Use
//! [`process::ProcessSpec`] when the work is better expressed as a receive loop,
//! async task, or blocking thread. The process module documents the tradeoffs.
//!
//! ## Runtime ownership and shutdown
//!
//! [`Vm`](crate::embed::Vm) owns one VM, its scheduler threads, and its
//! configured runtime resources. [`Node`](crate::process::Node) and
//! [`ProcessHandle`](crate::process::ProcessHandle) are cloneable, non-owning
//! routes into that VM: dropping either handle does not stop a process or keep
//! the VM alive.
//!
//! By default each `Vm` owns a Tokio runtime for native async work. An async
//! host can lend a runtime with
//! [`VmConfig::tokio_handle`](crate::embed::VmConfig::tokio_handle); that
//! runtime must outlive the VM and DREAM never shuts it down. `dreamvm-native`
//! does not re-export Tokio, so a host that lends a handle declares its own
//! Tokio dependency.
//!
//! Call [`Vm::stop`](crate::embed::Vm::stop) for a bounded graceful drain.
//! Dropping `Vm` performs immediate teardown instead. The explicit
//! `*_blocking` methods are for ordinary OS threads; they panic on a Tokio
//! current-thread runtime or from a DREAM scheduler slot or fiber. Prefer the
//! async sibling in async code.
//!
//! ## Cancellation
//!
//! Dropping an unfinished facade future cleans up the operation it owns:
//!
//! - spawn futures reap an unclaimed child;
//! - call and wait futures remove their reply alias or monitor without stopping
//!   the target process;
//! - send, cast, and detached-reply futures enqueue nothing if cancelled before
//!   VM ingress accepts them, but cannot recall an accepted message; and
//! - BEAM eval futures also stop their temporary runner.
//!
//! Once [`Vm::stop`](crate::embed::Vm::stop) is polled, shutdown continues even
//! if its awaiting task is cancelled. Deferred typed replies are owned by their
//! service and are cancelled when that service or VM stops. See the individual
//! method's `Cancellation` section for its exact commit boundary.
//!
//! ## Features
//!
//! The default `beam` feature includes BEAM execution and implies
//! `native-processes`. Both use the canonical heap and owned codec. To compile
//! only DREAM's Rust process model:
//!
//! ```toml
//! # From a sibling DREAM checkout; the crates are not published yet.
//! dreamvm-native = { path = "../dreamvm/crates/dreamvm-native", default-features = false, features = ["native-processes"] }
//! ```
//!
//! That build retains pids, mailboxes, links, monitors, supervision, and the
//! async-task, OS-thread, and scheduler-fiber process homes. It omits bytecode
//! execution, BIF implementations, ETS and port runtime support, distribution,
//! code loading, and runtime bundles. Canonical identity types such as
//! [`Port`](crate::process::Port) remain available for shared protocol types.
//!
//! ## Guides
//!
//! - [Coming from Rust](https://github.com/dreamvm/dreamvm/blob/main/docs/guides/coming-from-rust.md)
//!   introduces services, process homes, ownership, and testing.
//! - [Embedding DREAM](https://github.com/dreamvm/dreamvm/blob/main/docs/reference/rust-sdk/embedding.md) covers runtime
//!   bundles, host-owned Tokio runtimes, multiple VMs, and shutdown.
//! - [Failures and cancellation](https://github.com/dreamvm/dreamvm/blob/main/docs/reference/rust-sdk/lifecycle.md)
//!   lists timeout and cancellation behavior for each operation family.
//! - [SDK surface inventory](https://github.com/dreamvm/dreamvm/blob/main/docs/reference/rust-sdk/surface-inventory.md)
//!   lists the prelude and every named-module export.
//!
//! ## Testing
//!
//! `dreamvm-test` is the companion development dependency for VM
//! tests, real `.beam` fixtures, and differential oracles.
//!
//! ## Stability
//!
//! DREAM is pre-1.0. Module pages label API groups as `candidate` or
//! `experimental`; both may change before 1.0.
//!
#![forbid(unsafe_code)]
#![deny(missing_docs)]

#[cfg(not(any(feature = "native-processes", feature = "beam")))]
compile_error!("enable either the `native-processes` feature or the additive `beam` feature");

extern crate self as dreamvm_native;

/// Implementation paths used by macros re-exported through this facade.
///
/// These paths are not part of the author API. Macros use them so generated
/// code needs only the SDK dependency.
#[doc(hidden)]
pub mod __private {
    pub use dreamvm_bif_traits as bif_traits;
    pub use dreamvm_core_bif as core_bif;
    pub use dreamvm_core_heap as core_heap;
    pub use dreamvm_core_word as core_word;
    pub use dreamvm_error as error;
    pub use dreamvm_host_runtime as host_runtime;
    pub use dreamvm_messaging as messaging;
    pub use dreamvm_nif as nif;
    pub use dreamvm_process as process;
    pub use dreamvm_resources as resources;
    pub use dreamvm_term as term;
    pub use erly_symbols as symbols;
    pub use inventory;
    pub use tokio;
}

/// Register a typed Rust service that BEAM application code can start.
///
/// `type_name` is an exact atom name matched by
/// `dreamvm:spawn_native(Type, Arguments, Name)`. The constructor borrows a
/// decoded initialization value and returns the ordinary [`process::ServiceSpec`].
/// Choose a unique type name in the executable: starting a VM panics when two
/// registrations share one, rather than letting link order pick. Keep this synchronous
/// constructor short; use `ServiceSpec::typed_async` for asynchronous initialization.
/// Its specification must own everything needed after that call. `Name` from
/// BEAM overrides any registration in the specification. The child links to
/// its original caller and success follows initialization readiness.
///
/// Invalid arguments return `{error, badarg}` without starting a child;
/// decoder storage refusal returns `{error, system_limit}`. Constructor or
/// argument-retirement panic returns `{error, {rust_panic, MessageBinary}}`
/// through the existing factory-panic start settlement.
/// Canonical argument graphs use the ordinary [`codec::Decode`] contract,
/// including supported resources and funs; no ETF serialization is inserted.
///
/// ```no_run
/// use dreamvm_native::prelude::*;
/// #[derive(Decode)]
/// #[term(tuple)]
/// struct Init { initial: i64 }
/// struct Counter(i64);
/// impl TypedGenServer for Counter {
///     type Calls = NoMessage;
///     type Cast = NoMessage;
///     type Info = NoMessage;
/// }
/// fn counter(init: &Init) -> ServiceSpec {
///     let initial = init.initial;
///     ServiceSpec::typed(move || Counter(initial))
/// }
/// dreamvm_native::register_service!("counter", counter);
/// ```
#[cfg(feature = "beam")]
#[macro_export]
macro_rules! register_service {
    ($type_name:literal, $constructor:path) => {
        $crate::__private::inventory::submit! {
            $crate::__private::host_runtime::CompiledNativeChildRegistration {
                name: $type_name,
                prepare: |arguments, name, runtime| {
                    $crate::__private::host_runtime::prepare_registered_service(
                        arguments, name, runtime, $constructor,
                    )
                },
            }
        }
    };
}

mod fixed_atom {
    /// Construct an atom whose name is fixed in the program.
    ///
    /// The static lifetime keeps runtime-selected names on the VM-scoped
    /// [`Node::intern_atom`](crate::process::Node::intern_atom) path, where the
    /// owning VM can enforce its atom quota. As with
    /// [`Atom::known`](erly_symbols::Atom::known), a name longer than OTP's
    /// 255-character limit is a programmer error.
    ///
    /// # Panics
    ///
    /// Panics when `name` contains more than 255 Unicode characters.
    pub fn atom(name: &'static str) -> erly_symbols::Atom {
        erly_symbols::Atom::known(name)
    }
}

pub mod codec {
    //! Convert Rust values to and from BEAM terms.
    //!
    //! **Stability: candidate.** The API may still change before 1.0.
    //!
    //! `#[derive(Encode, Decode)]` defines a term shape for a Rust type.
    //! `Vec<u8>` follows generic list encoding; use [`Bytes`] when the
    //! protocol expects a binary. [`OwnedTerm`] carries an arbitrary detached
    //! term across threads or suspension. [`BigInt`] represents integers
    //! outside Rust's primitive ranges, and [`ConvError`] reports a typed
    //! conversion failure. Most protocol types should derive [`Encode`] and
    //! [`Decode`]. The selected codec installs values through a destination
    //! owned recipe and decodes from an exact owned result.
    //! For arguments with different Rust types, [`EncodeSource`]
    //! retains each value until the receiving VM builds it. Use
    //! [`OwnedDecodeSession`] to decode an open [`OwnedTerm`] reply in bounded
    //! slices, handling [`OwnedDecodeProgress`] and its capacity requests.
    //! A manual [`Encode`] implementation stages its value through
    //! [`EncodeContext`] and returns a [`BuiltTerm`] or a typed
    //! [`RegionSetTermBuildRejection`]. The context keeps destination ownership
    //! inside the runtime.
    //! A manual [`Decode`] implementation reads [`DecodeEvent`] values from
    //! [`DecodeCursor`] and reports [`DecodeProgress`] under the runtime's
    //! work budget. It can retain an opaque value without visiting its
    //! descendants, or use [`DecodeSkipState`] to discard an unknown value.
    //! A nested retained value shares its immutable backing, so a small field
    //! can keep large sibling payloads alive until its last owner is dropped.
    //! Typed call, eval and import errors keep the exact failed source beside
    //! the conversion error.
    //!
    pub use dreamvm_nif::selected_traits::{Decode, Encode};
    pub use dreamvm_nif::{BeamException, BigInt, Bytes, ConvError, ExceptionClass, OwnedTerm};
    pub use dreamvm_nif::{
        DecodeCursor, DecodeCursorProgress, DecodeEvent, DecodeProgress, DecodeSkipState,
        EncodeContext, NodeId, TermDocument,
    };
    pub use dreamvm_nif::{
        EncodeSource, OwnedDecodeCapacityFailure, OwnedDecodeCapacityRequest, OwnedDecodeProgress,
        OwnedDecodeRejection, OwnedDecodeSession,
    };
    pub use dreamvm_nif_derive::{NativeDecode as Decode, NativeEncode as Encode};
    pub use dreamvm_term::{BuiltTerm, RegionSetTermBuildRejection};
}

pub mod messaging {
    //! Typed mailbox protocols and reply capabilities.
    //!
    //! **Stability: experimental.** This vocabulary may change before 1.0.
    //!
    //! [`classify`] turns an owned mailbox term into a [`Delivery`] such as a
    //! call, cast, info message, lifecycle event, topology event, or foreign
    //! term; its [`KernelMask`] argument names the kernel-event sources the
    //! receiver subscribed to, and [`KernelMask::EMPTY`] classifies protocol
    //! traffic only. [`Request`] and its `#[reply(T)]` derive associate a call shape
    //! with its reply. [`ReplyTo`] is the capability answered through the
    //! receiving process context or a VM-scoped [`Node`](crate::process::Node).
    //! Classification and replies retain the canonical owned value and exact
    //! receiving VM scope.
    //! [`Dest`] and [`IntoDest`] describe destinations inside a VM; off-VM
    //! [`Node`](crate::process::Node) operations use VM-scoped
    //! [`NodeDest`](crate::process::NodeDest) values instead. Process-home
    //! requests return [`ProcessCallError`] and accept [`Timeout`].
    pub use dreamvm_messaging::traits::Request;
    pub use dreamvm_messaging::{
        Delivery, Dest, DownObject, IntoDest, KernelMask, NodeDownReason, NodeInfo, NodeType,
        ProcessCallError, ReplyError, ReplyScopeError, ReplyTo, Sig, Timeout, UnroutableDest,
        classify,
    };
    pub use dreamvm_nif_derive::NativeRequest as Request;
}

#[cfg(feature = "beam")]
pub mod bif {
    //! Define native functions served through an existing BEAM module.
    //!
    //! **Stability: experimental.** [`macro@bif`] generates registration and
    //! the lexical dispatch shim. The runtime owns reduction accounting and
    //! panic isolation.
    //!
    //! When keeping an unchanged NIF wrapper module, pass the generated
    //! `*_BIF` constants to [`register_nif_interception`]. The declaration is
    //! checked as an exact function set when the VM starts, so a mistyped
    //! module or omitted native function fails before the wrapper is loaded.
    //!
    //! Declare the BEAM `arity` explicitly: the lexical Rust callback takes
    //! the call context and argument cohort rather than one parameter per
    //! BEAM argument. `name` defaults to the Rust function name, and `cost`
    //! defaults to one reduction. [`macro@bif_module`] supplies the module
    //! name for a group of declarations.
    //!
    //! The default callback receives `BifArgs` and `NativeCall` to project
    //! arguments and install a result inside the executing process's term
    //! scope. It returns `NativeOutcome` and declares its BEAM arity
    //! explicitly. The body checks projected arguments and uses
    //! `NativeCall` to return a value or raise a BEAM exception.
    //!
    //! Process-aware declarations add a scoped `ProcessBifContext`. Its
    //! owned `apply` and `apply_fun` operations can suspend an MFA or owned fun
    //! call and return through a one-shot completion recipe. Borrowed arguments and contexts remain
    //! confined to the original callback. Dirty BIF registration is unavailable.
    //!
    //! ```
    //! use dreamvm_native::bif::{BifArgs, NativeCall, NativeOutcome, bif};
    //!
    //! #[bif(module = "native_example", arity = 0)]
    //! fn always_true<'call>(
    //!     call: &mut NativeCall<'call>,
    //!     args: BifArgs<'call>,
    //! ) -> NativeOutcome<'call> {
    //!     call.return_bool(args, true)
    //!         .expect("the result fits in the current process")
    //! }
    //! ```
    //!
    //! ## What the macro generates
    //!
    //! `#[bif]` adds a dispatch shim, reduction-cost function, metadata,
    //! and link-time registration. Each declaration uses the lexical callback
    //! shape above with an explicit BEAM arity.
    //!
    pub use dreamvm_bif_macro::{bif, bif_module};
    pub use dreamvm_bif_traits::{
        BifArgs, ExceptionSpec, MapLookupRejection, MapValueRef, NativeBuild, NativeBuilt,
        NativeCall, NativeOutcome, RegionSetIntegerSignMagnitude, RegionSetListVisit, TermRef,
        TermRefListItem,
    };
    pub use dreamvm_code_server::register_nif_interception;
    pub use dreamvm_error::{ResumeRecipe, resume};
    pub use dreamvm_messaging::ProcessApplyResult;
    pub use dreamvm_process::ProcessBifContext;
    pub use dreamvm_resources::cancel::CancelToken;
}

pub mod embed {
    //! Run one or more local DREAM VMs inside a Rust application.
    //!
    //! **Stability: experimental.** This API may change before 1.0.
    //!
    //! [`Vm::start`] boots a VM from [`VmConfig::new`], with builders for
    //! runtime ownership, atom and process limits, and shutdown. BEAM-capable builds
    //! also configure the VM environment and runtime bundle. [`Vm::node`]
    //! returns its typed [`Node`](crate::process::Node) handle, and
    //! [`Vm::stop`] runs the bounded application drain and reports a
    //! [`ShutdownOutcome`]. With `beam`, `VmConfigNodeExt::named_node`
    //! attaches one VM-local named distribution service without implicit peer
    //! connections. `LocalCluster` composes several such VMs into an explicit
    //! in-process full mesh with shared EPMD ownership.
    //!
    //! # Examples
    //!
    //! ```no_run
    //! use dreamvm_native::prelude::*;
    //!
    //! fn main() -> Result<(), Box<dyn std::error::Error>> {
    //!     let vm = Vm::start_blocking(VmConfig::new())?;
    //!     let node = vm.node().clone();
    //!     // Give `node` to host threads or tasks which need to reach the VM.
    //!     assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    //!     assert_eq!(node.name().as_str(), "nonode@nohost");
    //!     Ok(())
    //! }
    //! ```
    //!
    //! `Node` clones are non-owning. They remain valid values after shutdown,
    //! but operations which need the stopped VM return their typed `VmStopped`
    //! error.
    //!
    //! # Runtime ownership and shutdown
    //!
    //! Each [`Vm`] owns its scheduler threads and VM state. By default it also
    //! owns the Tokio runtime used for async process homes and VM services.
    //! [`VmConfig::tokio_handle`] borrows a host runtime instead; the host must
    //! keep that runtime alive until the VM stops, and DREAM never shuts it down.
    //!
    //! [`Vm::stop`] consumes the owner and performs the configured graceful
    //! drain. Dropping `Vm` performs immediate teardown. Once the async stop is
    //! polled, it continues to stop the VM even when the awaiting task is
    //! cancelled. Blocking lifecycle methods panic on a Tokio current-thread
    //! runtime or from a DREAM scheduler slot or fiber.
    //!
    //! The Cargo feature selects which capabilities can be configured; the
    //! [`VmConfig`] selects what each VM actually loads. A fresh config has
    //! an empty code path and is ready for native Rust processes. Runtime
    //! bundles and library directories add BEAM code explicitly.
    //!
    //! [`BootError`] has the same matchable shape in native-only and
    //! feature-unified builds. [`BootError::Beam`] carries an opaque
    //! [`BeamBootError`]; use [`BeamBootError::stage`] to classify it and the
    //! typed source accessors to inspect the concrete failure. Caught BEAM
    //! failures expose their reason as an [`OwnedTerm`](crate::codec::OwnedTerm)
    //! instead of diagnostic text.
    //! [`BootError::Runtime`] retains the scheduler infrastructure error, while
    //! async startup and shutdown keep cancelled and panicked Tokio host tasks
    //! distinct in [`BootError`] and [`ShutdownError`]. Nested failures are
    //! available through `std::error::Error::source`.
    //!
    //! With `beam`, named-node and local-cluster results are equally inspectable
    //! through this module. `EpmdOwnership` describes whether a cluster owns its
    //! discovery service. `EpmdStartError`, `NodeCoordError`, and
    //! `SpawnLimitError` name the concrete sources retained by
    //! `LocalClusterStartError` and `NamedNodeBootError`, so an application can
    //! match them without depending on DREAM's node or process internals.
    #[cfg(feature = "beam")]
    pub use dreamvm_host_runtime::{
        AppKeysLoadError, ApplicationBundle, ApplicationBundleError, BeamEnvironment,
        BeamEnvironmentError, BootExecError, ChildCommandInstallError, ChildCommandPolicy,
        ChildCommandPolicyError, DistributedSpawnCleanupLimit, DistributedSpawnCleanupLimitError,
        EmbeddedApplication, MAX_SCHEDULERS, NativeImportTargets, RuntimeArchiveError,
        RuntimeBundle, RuntimeBundleError, RuntimeProfile, SchedulerTopology,
        SchedulerTopologyError,
    };
    pub use dreamvm_host_runtime::{
        AtomLimit, AtomLimitError, BeamBootError, BeamBootStage, BootError, SchedulerRuntimeError,
        ShutdownError, ShutdownOutcome, Vm, VmConfig,
    };
    #[cfg(feature = "beam")]
    pub use dreamvm_node::{
        BeamBootErrorNodeExt, EpmdOwnership, EpmdStartError, EpmdStrategy, LocalCluster,
        LocalClusterConfig, LocalClusterMemberError, LocalClusterStartError, NamedNodeBootError,
        NamedNodeConfig, NodeCoordError, VmConfigNodeExt,
    };
    #[cfg(feature = "beam")]
    pub use dreamvm_process::SpawnLimitError;
}

pub mod process {
    //! Services, supervision, and native process homes.
    //!
    //! **Stability: experimental.** Typed and ETF-level services plus the
    //! async, thread, and fiber process tiers are available and still evolving.
    //! Scheduler-level integration stays in the runtime crates that own it.
    //!
    //! [`Node`] spawn methods return a VM-scoped [`ProcessHandle`]. Call, cast,
    //! or send through the handle directly, or pass it as a [`NodeDest`] to the
    //! `Node` that created it. Independent local VMs can produce equal canonical
    //! [`ErlPid`] values, so `Node` does not accept an unbound raw pid as a
    //! destination. Use [`Node::try_assume_pid_scope`] when a trusted protocol
    //! supplies a raw pid that should be routed through that node. The import
    //! validates identities that claim to belong to the current VM, but does
    //! not check liveness or reachability. [`ProcessHandle::pid`]
    //! borrows the provenance-preserving [`Pid`]; [`ProcessHandle::erly_pid`]
    //! explicitly projects [`ErlPid`] for protocols and diagnostics.
    //!
    //! [`Node::multi_call`] and [`Node::multi_call_blocking`] return one
    //! ordered [`MultiCallOutcome`] per destination. Each outcome keeps the
    //! decoded reply or its full [`CallError`], so partial failure does not
    //! discard the reason. Inspect the returned [`NodeDest`] with
    //! [`NodeDest::as_process`] or [`NodeDest::as_local_name`]; BEAM-capable
    //! builds add accessors for named-node, `global`, and `via` addresses. The
    //! value implements equality and hashing over the complete address,
    //! including a process handle's VM scope. The destination representation
    //! is private, and the [`CallError`] and [`SendError`] variant sets are
    //! feature-invariant, so another dependency enabling `beam` cannot
    //! invalidate native application source.
    //!
    //! Detached work can keep an arbitrary
    //! [`OwnedTerm`](crate::codec::OwnedTerm), then consume it through
    //! [`ProcessHandle::send_owned`] or [`Node::send_owned`] without encoding
    //! and detaching it again. Their blocking siblings provide the same
    //! ownership handoff to ordinary threads. [`Node::make_ref`] constructs a
    //! fresh provenance-bearing [`Ref`] for correlation tags; pass that
    //! semantic value directly to a typed send or include it in a typed call
    //! request.
    //!
    //! Lifecycle waits use BEAM monitor semantics. Async code chooses
    //! [`ProcessHandle::wait`] or [`ProcessHandle::wait_timeout`]; an ordinary
    //! host thread chooses [`ProcessHandle::wait_blocking`] or
    //! [`ProcessHandle::wait_timeout_blocking`]:
    //!
    //! ```
    //! use std::time::Duration;
    //! use dreamvm_native::codec::OwnedTerm;
    //! use dreamvm_native::process::{ProcessHandle, WaitError};
    //!
    //! fn wait_for_shutdown(worker: &ProcessHandle) -> Result<OwnedTerm, WaitError> {
    //!     worker.wait_timeout_blocking(Duration::from_secs(2))
    //! }
    //! ```
    //!
    //! A timeout unregisters the monitor and leaves the target process alone.
    //! Dropping an unfinished call or wait future performs the same caller-side
    //! cleanup and does not stop the target. Spawn futures instead own their
    //! provisional child and reap it if the caller cancels before receiving a
    //! handle. Send, cast, and detached-reply futures have an ingress commit
    //! point: cancellation before acceptance sends nothing; an accepted message
    //! cannot be recalled. Individual methods document their exact boundary.
    //!
    //! ## Receive-loop processes
    //!
    //! Use [`ProcessSpec`] for a native process that is better expressed as a
    //! receive loop than a gen server callback. `async_task` runs on Tokio,
    //! `thread` runs on an admission-controlled OS thread, and `fiber` runs on
    //! a VM-owned coroutine stack in the scheduler. Each has a pid, mailbox,
    //! links, monitors, and supervision behavior.
    //! [`AsyncProcessSpec`], [`ThreadProcessSpec`], and [`FiberProcessSpec`]
    //! name the three resulting spec types when an application needs a return
    //! type or reusable supervisor factory:
    //!
    //! ```
    //! use dreamvm_native::prelude::*;
    //! use dreamvm_native::process::{AsyncProcessSpec, Child};
    //!
    //! fn worker() -> AsyncProcessSpec {
    //!     AsyncProcessSpec::async_task(|_ctx| async { Ok(()) })
    //! }
    //!
    //! let child = Child::process(atom("worker"), worker);
    //! # let _ = child;
    //! ```
    //!
    //! A helper that accepts more than one spec type can use the sealed
    //! [`ProcessHome`] bound. Ordinary construction and spawning infer it.
    //!
    //! ```
    //! use dreamvm_native::process::{
    //!     Node, ProcessHandle, ProcessHome, ProcessSpec, SpawnError,
    //! };
    //!
    //! fn spawn<H: ProcessHome>(
    //!     node: &Node,
    //!     spec: ProcessSpec<H>,
    //! ) -> Result<ProcessHandle, SpawnError> {
    //!     node.spawn_process_blocking(spec)
    //! }
    //! ```
    //!
    //! Use [`Node::with_process`] to borrow one real Async process context from
    //! an external request handler. Its body, inputs and result may borrow local
    //! non-Send values. The body stays on the caller's executor; a multithreaded
    //! executor may move a Send future between threads. Thread and Fiber homes
    //! retain their own original thread contracts. Repeated operations share one
    //! pid, dictionary and mailbox until the scope closes. [`ProcessScopeError`]
    //! distinguishes admission, Rust panic and process closure. Importing a pid
    //! with [`Node::try_assume_pid_scope`] supplies only a sending address;
    //! isolated evaluation uses its own process for each invocation.
    //!
    //! Async and thread bodies receive [`Delivery`](crate::messaging::Delivery)
    //! values through [`AsyncCtx`] or [`ThreadCtx`]. Async bodies use
    //! [`probe`](AsyncCtx::probe) to inspect resident queued work; thread bodies
    //! use synchronous [`probe`](ThreadCtx::probe), which blocks for the owner
    //! roundtrip. Both provide
    //! [`recv_timeout`](AsyncCtx::recv_timeout) with [`RecvTimeout`].
    //! A fiber body receives a [`Fiber`] with straight-line `recv`,
    //! [`recv_timeout`](Fiber::recv_timeout), `recv_refs`, and `sleep` operations. Use
    //! any context's `send` method for typed pid or registered-name messages;
    //! all three also provide `reply`, local-pid link and monitor effects, and
    //! scheduler-owned one-shot timers. Timer delays use [`Duration`](std::time::Duration);
    //! nonzero fractional milliseconds round up so a timer never fires earlier
    //! than requested. Each context's `resource_owner` method
    //! returns the VM-scoped capability used by
    //! [`Resource::new_owned`](crate::resources::Resource::new_owned) and
    //! [`Resource::track_owner`](crate::resources::Resource::track_owner). A
    //! `ReplyTo` moved into detached work
    //! can instead be answered with [`Node::reply`], which waits for VM ingress
    //! capacity and verifies that the capability came from the same VM.
    //! Synchronous hosts use [`Node::reply_blocking`]. [`ProcessMonitor`] is the
    //! typed handle for lifecycle monitors, and [`ProcessEffectError`] reports
    //! effects that could not be applied. Both live here with the contexts that
    //! produce them; [`messaging`](crate::messaging) owns mailbox protocol
    //! shapes.
    //!
    //! Process bodies return a typed exit result through
    //! `SelectedNativeExitSource`. Its `shutdown` and `stop` constructors
    //! retain a rootless semantic source for scheduler-local construction.
    //! Every service and process home returns [`SpawnError`], so initialization,
    //! registration, admission, and allocation failures use one structurally
    //! matchable contract.
    //!
    //! ## Supervision
    //!
    //! Build a [`SupervisorSpec`] and start it with
    //! [`Node::spawn_supervisor`]. The returned [`SupervisorHandle`] can add,
    //! stop, restart, and delete children while the tree is running.
    //! [`Child::service`] accepts the same cloneable [`ServiceSpec`] used by
    //! direct starts. Its factory returns fresh service state for the initial
    //! process and every restart; registration, hibernation, and pending-work
    //! policy stay on that specification. [`Child::process`] asks for a fresh
    //! `ProcessSpec` because each spec owns an `FnOnce` body.
    //! [`SupervisorStrategy`] selects
    //! `one_for_one`, `one_for_all`, or `rest_for_one`; restart type, shutdown
    //! policy, intensity, and nested supervisors use the ordinary OTP
    //! vocabulary. Startup returns after every initial child acknowledges
    //! initialization and rolls back the partial tree on the first failure. No
    //! OTP code path is required for a Rust-only tree.
    //!
    //! ## Typed callbacks
    //!
    //! Implement [`TypedGenServer`], construct a [`ServiceSpec::typed`] factory,
    //! and pass it to [`Node::spawn_service`]: the
    //! callbacks speak the [`codec`](crate::codec), not raw terms. List request
    //! types with [`calls!`](calls), then implement [`HandleCall<R>`](HandleCall)
    //! for each one; its [`Request`](crate::messaging::Request) determines the
    //! [`TypedCallReply`] type. `ProcessHandle::cast` and `Node::cast` deliver
    //! decoded values to `handle_cast`; a bare send goes to `handle_info`. The
    //! service owns its state, so callbacks update it through `&mut self` and
    //! return only a [`TypedCallReply`] or [`TypedAction`]. Typed mismatches
    //! use the channel-specific foreign callback: unknown calls stop with
    //! `{bad_call, Request}` by default, while unknown casts and info messages
    //! are dropped. Projection or storage refusal uses the matching
    //! `handle_{call,cast,info}_decode_rejected` callback, whose default stops
    //! with `system_limit` for storage and `badarg` for other codec refusals.
    //! Each callback receives the original parsed value and exact
    //! `OwnedDecodeRejection`; calls retain the ordinary reply capability.
    //! The same request definitions serve Elixir callers, native `Node::call`,
    //! and the service itself.
    //!
    //! Use [`TypedCallReply::defer`] when the service should keep processing
    //! messages while an asynchronous reply is prepared. DREAM routes the
    //! future's typed result through the original gen_call alias. The future is
    //! service-owned: a panic exits the service with `{rust_panic, Message}`;
    //! stopping the service or VM cancels unfinished replies. Manually replying
    //! through a cloned [`Node`] remains the explicit detached-work alternative.
    //!
    //! By default, a typed service exits when a linked process exits, as an OTP
    //! `gen_server` does. Override
    //! [`TypedGenServer::trap_exit`] only when the service needs linked exits as
    //! mailbox messages.
    //!
    //! ### Starting an existing service value
    //!
    //! A preconstructed Rust value starts through [`ServiceStart::typed`] and
    //! [`Node::spawn_service_once`]. The anonymous
    //! [`Node::spawn_typed_gen_server`] method is the shortest form when no
    //! registration or process policy is needed. BEAM callers can start compiled
    //! Rust process factories installed by the runtime through
    //! `dreamvm:spawn_native/2,3`; this does not enable BEAM-callable Rust
    //! function, BIF, or Rustler registration.
    //!
    //! [`Atom`], [`NodeName`], [`Pid`], [`Port`], [`Ref`], and [`Mfa`] are the
    //! identity types the host API speaks. Use [`atom`] for a name fixed in the
    //! program and [`Node::intern_atom`] for a name selected at runtime.
    //! [`AtomInternError`] reports VM lifecycle and atom-policy failures;
    //! [`AtomError`] and [`MfaParseError`] cover unscoped identity parsing.
    //!
    //! Implement [`raw::GenServer`] when the callback must inspect raw ETF
    //! terms or system messages, then use
    //! [`ServiceSpec::gen_server`]. Implement [`raw::Hibernate`] and use
    //! [`ServiceSpec::hibernating_gen_server`] when its Rust state can be
    //! compacted while idle. Scheduler-level spawn functions are runtime
    //! implementation details and are not part of this SDK.
    pub use crate::fixed_atom::atom;
    #[cfg(feature = "beam")]
    pub use crate::register_service;
    pub use dreamvm_host_runtime::AtomTableError;
    pub use dreamvm_host_runtime::HibernateAfter;
    pub use dreamvm_host_runtime::ProcessApplyError;
    pub use dreamvm_host_runtime::ProcessCallError;
    pub use dreamvm_host_runtime::SelectedNativeExitSource;
    pub use dreamvm_host_runtime::{
        AsyncCtx, AtomInternError, AutoShutdown, CallError, Child, ChildType, DetachedReplyError,
        EvalError, HandleCall, IntoNodeDest, Modules, MultiCallOutcome, NoMessage, Node, NodeDest,
        NodeDestError, PendingWorkLimit, PendingWorkLimitError, PendingWorkLimits,
        ProcessEffectError, ProcessHandle, ProcessHome, ProcessLimit, ProcessLimitError,
        ProcessMonitor, ProcessScopeError, ProcessSpec, RecvTimeout, ReferenceMintError,
        RegisteredNameOwner, ResolveError, RestartType, SendError, ServiceContext,
        ServiceInitContext, ServiceSpec, ServiceStart, Shutdown, SpawnError, SpecError,
        SupervisorChild, SupervisorChildCounts, SupervisorChildStartError, SupervisorChildStatus,
        SupervisorHandle, SupervisorOperationError, SupervisorSpec, SupervisorStartError,
        SupervisorStrategy, ThreadCtx, TryRecvError, TypedAction, TypedActionApply, TypedCallApply,
        TypedCallReply, TypedDeferredReply, TypedGenServer, TypedHibernate, WaitError, calls,
    };

    /// A reusable specification for a process hosted on a Tokio task.
    pub type AsyncProcessSpec =
        dreamvm_host_runtime::ProcessSpec<dreamvm_host_runtime::home::AsyncTask>;

    /// A reusable specification for a process hosted on a bounded OS thread.
    pub type ThreadProcessSpec =
        dreamvm_host_runtime::ProcessSpec<dreamvm_host_runtime::home::Thread>;

    /// A reusable specification for a process hosted on a VM-owned fiber stack.
    pub type FiberProcessSpec =
        dreamvm_host_runtime::ProcessSpec<dreamvm_host_runtime::home::Fiber>;
    #[cfg(feature = "beam")]
    pub use dreamvm_host_runtime::CompileError;
    // Every fiber-owned type is re-exported under a Fiber-prefixed name.
    // FiberRecvTimeout differs from RecvTimeout because a fiber mailbox never
    // closes; FiberTimeout is the wait-deadline input only fiber operations
    // accept, since off-VM calls deliberately require a finite Duration.
    pub use dreamvm_fiber::{
        CallError as FiberCallError, EvalError as FiberEvalError, Fiber,
        MultiCallOutcome as FiberMultiCallOutcome, RecvTimeout as FiberRecvTimeout,
        Timeout as FiberTimeout, UnroutableDest as FiberUnroutableDest,
    };
    pub use dreamvm_term::{Pid, Port, Ref};
    pub use erly_symbols::{
        Atom, AtomError, Mfa, MfaParseError, NodeName, Pid as ErlPid, Port as ErlPort,
        Ref as ErlRef,
    };

    /// ETF-level services and native callback escape hatches.
    ///
    /// **Stability: experimental.**
    ///
    /// Prefer [`TypedGenServer`] for application protocols. This module is for
    /// services that intentionally inspect raw BEAM terms or implement an open
    /// wire protocol. [`raw::Call`] carries a consuming [`raw::ReplyTo`]
    /// capability, so delayed replies do not expose OTP's reply-tag
    /// representation.
    pub mod raw {
        pub use dreamvm_host_runtime::raw_gen_server::{
            Action, ActionApply, Call, CallApply, CallReply, Context, EffectError, GenServer,
            Hibernate, ReplyError, ReplyTo, SysReply, SystemMessage, TermConversionError, Timeout,
        };
        pub use erly_etf::Term as EtfTerm;
    }
}

pub mod imports {
    //! Call BEAM modules from Rust through typed imports.
    //!
    //! **Stability: experimental.**
    //!
    //! [`macro@beam_module`] turns body-less Rust signatures into typed calls to
    //! a BEAM module.
    //!
    //! # Examples
    //!
    //! ```no_run
    //! # #[cfg(feature = "beam")]
    //! # mod isolated {
    //! use std::time::Duration;
    //! use dreamvm_native::imports::{ImportError, beam_module};
    //! use dreamvm_native::process::Node;
    //!
    //! #[beam_module("erlang")]
    //! mod erlang {
    //!     #[import]
    //!     pub fn length(values: Vec<u64>) -> u64;
    //! }
    //!
    //! async fn list_length(node: &Node) -> Result<u64, ImportError> {
    //!     erlang::length(node, vec![10, 20, 30], Duration::from_secs(2)).await
    //! }
    //! # }
    //! ```
    //!
    //! # Generated API
    //!
    //! Plain `#[import]` generates an async wrapper with the declared name plus
    //! explicit `_blocking` and `_fiber` wrappers. Each takes a timeout and
    //! uses an isolated BEAM process through [`Node`](crate::process::Node).
    //! These Node adapters require the `beam` feature.
    //! `#[import(process)]` takes an exclusive Async or service initialization
    //! context and generates `_blocking` for Thread and `_fiber` for cooperative
    //! Fiber execution. It uses the
    //! original PID, mailbox and dictionary, without a timeout argument.
    //! Arguments encode and retire before the returned future is polled.
    //! Dropping an active process import cancels that original process.
    //! Native-only runtimes return [`ImportError::Unavailable`].
    //! The `_prepare` sibling returns an owned [`ProcessImport<T>`] for typed
    //! or raw service actions. It retains no borrowed callback context. Use
    //! `TypedCallReply::import`, `TypedAction::import`, or their raw counterparts
    //! to decode and resume through the original state-aware continuation.
    //!
    //! Every wrapper returns `Result<T, `[`ImportError`]`>`. The macro also
    //! registers each target for boot and reload validation.
    //!
    //! Dropping an async call or exiting a waiting fiber cancels its isolated
    //! helper process.
    //!
    //! Import targets are checked when the VM starts. A loaded module that is
    //! missing an imported export fails boot. A module that is not loaded yet
    //! is checked when it loads, and the generated wrapper reports
    //! [`ImportError`] if the target is unavailable when called. Strict mode
    //! additionally rejects a reload that would remove an imported export.
    pub use dreamvm_nif::ImportError;
    pub use dreamvm_nif::imports::ProcessImport;
    pub use dreamvm_nif_derive::native_beam_module as beam_module;
}

pub mod resources {
    //! Shared Rust state behind a BEAM resource handle.
    //!
    //! **Stability: experimental.** Resource ergonomics are still evolving.
    //!
    //! A [`Resource`] wraps `Send + Sync + 'static` state. Add
    //! [`macro@resource`] to the state type, then construct it with
    //! [`Resource::new`]. The attribute implements [`NifResource`], and
    //! its live-allocation count is host-process-wide rather than VM-bound.
    //! [`OnOwnerDown`] is the cleanup hook that fires when the owning process
    //! exits. A synchronous BIF or intercepted native call captures that
    //! process and its VM together with [`ResourceOwner::current`] before
    //! creating an owner-tracked resource. Native process bodies borrow the
    //! same capability from `AsyncCtx::resource_owner`,
    //! `ThreadCtx::resource_owner`, or `Fiber::resource_owner` instead of using
    //! ambient interpreter state.
    //! [`ResourceRef`] is the type-erased handle stored in a BEAM term;
    //! [`ResourceError`] reports closed, poisoned, and mismatched handles.
    //!
    //! # Examples
    //!
    //! ```
    //! use std::sync::atomic::{AtomicU64, Ordering};
    //! use dreamvm_native::resources::{Resource, ResourceError, resource};
    //!
    //! #[resource(name = "request_counter")]
    //! struct RequestCounter(AtomicU64);
    //!
    //! let counter = Resource::new(RequestCounter(AtomicU64::new(0)));
    //! counter.with_value(|state| {
    //!     state.0.fetch_add(1, Ordering::Relaxed);
    //! })?;
    //! assert_eq!(
    //!     counter.with_value(|state| state.0.load(Ordering::Relaxed))?,
    //!     1,
    //! );
    //! # Ok::<(), ResourceError>(())
    //! ```
    pub use dreamvm_nif::{
        NifResource, OnOwnerDown, Resource, ResourceError, ResourceOwner, ResourceOwnerError,
        ResourceRef, ResourceState,
    };
    pub use dreamvm_nif_derive::native_resource as resource;
}

pub mod introspection {
    //! Typed views of DREAM process and memory state.
    //!
    //! **Stability: experimental.** Field sets and names may still change.
    //!
    //! [`ProcessSummary`] and [`MemoryStats`] describe scheduler-owned state.
    //! [`ProcessHandle::summary`](crate::process::ProcessHandle::summary) reads
    //! one process. [`Node::memory_stats`](crate::process::Node::memory_stats)
    //! reads process-tier totals for the VM. Both ask the scheduler for a
    //! point-in-time value without blocking the caller's async task; explicit
    //! `_blocking` twins are available to synchronous hosts. Neither exposes
    //! scheduler-owned tables directly. Rust-owned heap memory is not included.
    pub use dreamvm_bif_traits::{MemoryStats, ProcessSummary};
    pub use dreamvm_host_runtime::IntrospectionError;
}

/// The application prelude: `use dreamvm_native::prelude::*;`.
///
/// This is the small common path for defining typed protocols and services,
/// running receive-loop processes, and embedding a VM. More specialized APIs
/// remain available through [`embed`], [`process`], [`resources`], and the
/// other named modules. BEAM-capable builds additionally provide `bif`,
/// and `imports`.
///
/// Stability: each item keeps its home module's tier (`candidate` or
/// `experimental`); both may change before 1.0.
pub mod prelude {
    pub use crate::codec::{Bytes, Decode, Encode, OwnedDecodeRejection, OwnedTerm};
    #[cfg(feature = "beam")]
    pub use crate::embed::DistributedSpawnCleanupLimit;
    // `VmConfigNodeExt` carries `named_node`, which the embedding docs tell
    // readers to call on a `VmConfig`. Without it in scope the call fails to
    // compile, so it belongs beside `VmConfig` rather than one module away.
    #[cfg(feature = "beam")]
    pub use crate::embed::VmConfigNodeExt;
    pub use crate::embed::{AtomLimit, ShutdownError, ShutdownOutcome, Vm, VmConfig};
    pub use crate::messaging::{Delivery, DownObject, Request};
    pub use crate::process::SelectedNativeExitSource;
    pub use crate::process::{
        Atom, HandleCall, NoMessage, Node, NodeName, PendingWorkLimits, Pid, ProcessHandle,
        ProcessLimit, ProcessSpec, ServiceContext, ServiceInitContext, ServiceSpec, TypedAction,
        TypedActionApply, TypedCallReply, TypedGenServer, atom, calls,
    };
}

/// Next-generation zero-AST Rust SDK surface backed directly by
/// `dreamvm-core-{word,heap,bif,actor}` and `dreamvm-host-runtime::core_host`.
#[doc(hidden)]
pub mod core_sdk {
    /// Zero-AST `BeamEncode` and zero-allocation `BeamDecode` codecs + inline caches.
    pub mod codec {
        pub use dreamvm_host_runtime::core_host::{decode_from_detached, encode_to_detached};
        pub use dreamvm_nif::core_codec::{
            BeamDecode, BeamEncode, BifCtxSink, CachedAtomKey, CoreDecodeError, CoreEncodeError,
            EncodedPayload, FlatMapFieldCache, HeapMutSink, InlineWords, InlineWordsSink, TermSink,
            TurnByteScratch, TurnDecoder, encode_inline_or_slab, encode_to_bif_ctx,
            encode_to_detached_slab, encode_to_inline_words,
        };
        pub use dreamvm_nif_derive::{
            NativeBeamDecode as BeamDecode, NativeBeamEncode as BeamEncode,
        };
    }

    /// Cold-table resource handles (`HDR_COLD_HANDLE`) and owner-down capabilities.
    pub mod resources {
        pub use dreamvm_resources::core_resource::{
            ColdResourceArc, CoreOnOwnerDown, CorePid, CoreResource, CoreResourceOwner,
            CoreResourceOwnerRegistry, CoreResourceTypeRegistry, ResourceError, ResourceOwnerError,
            WeakCoreResource,
        };
    }

    /// Embedded VM ownership (`CoreVm`, `CoreVmConfig`, `CoreVmBuilder`).
    pub mod embed {
        #[cfg(feature = "beam")]
        pub use dreamvm_host_runtime::core_host::CoreSimVm;
        pub use dreamvm_host_runtime::core_host::{
            CoreBootError, CoreShutdownOutcome, CoreVm, CoreVmBuilder, CoreVmConfig,
        };
    }

    /// Polyglot Rust process homes (`CoreAsyncCtx`, `CoreThreadCtx`, `CoreFiberCtx`,
    /// `CoreTypedService`, `CoreRawGenServerDriver`, and `CoreNode::with_process`).
    pub mod process {
        pub use dreamvm_host_runtime::core_host::{
            CoreApplyError, CoreAsyncCtx, CoreBoundaryOutcome, CoreCallError, CoreCallFuture,
            CoreCallReply, CoreCastAction, CoreDeferredReply, CoreDest, CoreFiberCoroutine,
            CoreFiberCtx, CoreFiberStep, CoreNode, CoreProcessHandle, CoreProcessSpec,
            CoreRawGenServerDriver, CoreRecvTimeoutError, CoreRegisterError, CoreScopedCtx,
            CoreSendError, CoreServiceCtx, CoreServiceInitCtx, CoreSpawnError, CoreThreadCtx,
            CoreTypedService, GenCallFrom,
        };
    }

    /// OTP supervision and `erly-*-host-core` runtime hosts over `DirectNodeSubstrate`
    /// and `QueuedNodeSubstrate`.
    pub mod hosts {
        #[cfg(feature = "beam")]
        pub use dreamvm_host_runtime::core_host::{
            CoreCapturingIoSink, CoreCodeHost, CoreErpcHost, CoreFileHost, CoreGlobalHost,
            CoreIoHost, CorePgHost, CorePgScopeSnapshot,
        };
        pub use dreamvm_host_runtime::core_host::{
            CoreChildStarter, CoreSupervisedChild, CoreSupervisorHost,
        };
    }
}
