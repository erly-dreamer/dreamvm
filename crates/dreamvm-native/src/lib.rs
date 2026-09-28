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
//!     ) -> TypedCallReply<i64> {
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
//!   list, with [`ByteList`](crate::codec::ByteList) making that shape explicit
//!   in typed boundary signatures.
//! - [`messaging`] provides typed requests, destinations, deliveries, and reply
//!   capabilities.
//! - [`process`] provides typed and ETF-level services, supervision, and async,
//!   scheduler-fiber, and bounded OS-thread process homes.
//! - [`embed`] runs DREAM inside a Rust program.
//! - [`resources`] stores shared Rust state behind BEAM resource handles.
//! - [`introspection`] reads process and memory information.
//!
//! With the default `beam` feature, the `bif`, `env`, `imports`, and `config`
//! modules add the BEAM-facing authoring APIs.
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
//! `native-processes`. To compile only DREAM's Rust process model:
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
    pub use dreamvm_error as error;
    pub use dreamvm_messaging as messaging;
    pub use dreamvm_nif as nif;
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub use dreamvm_nif::__private::resources;
    #[cfg(feature = "term-heap-kernel-migration")]
    pub use dreamvm_resources as resources;
    pub use dreamvm_process as process;
    pub use dreamvm_term as term;
    pub use erly_symbols as symbols;
    pub use inventory;
    pub use tokio;

    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    pub fn read_app_env<T: nif::Decode>(
        env: &mut dyn bif_traits::EnvOps,
        registration: &nif::app_env::AppEnvRegistration,
    ) -> Result<T, nif::AppEnvError> {
        nif::app_env::decode_lookup_result(
            env.application_env(registration.app, registration.key),
            registration,
        )
    }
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
    //! `Vec<u8>` follows the generic list encoding; use [`Bytes`] when the
    //! protocol expects a binary. Use [`ByteList`] in a typed boundary
    //! signature, or `#[term(byte_list)]` on a derived field, so the list shape
    //! is intentional. [`IoData`] flattens iodata during decode and can move
    //! that buffer into [`Bytes`]. All three owned byte wrappers support
    //! borrowed `&[u8]` lookup when used as map or set keys.
    //! [`TermRef`] provides a borrowed view for [`DecodeRef`] and supports
    //! exact comparison or collection lookup without detaching the value.
    //! [`OwnedTerm`] carries an arbitrary detached term across threads or
    //! suspension. Both term forms use exact BEAM equality, ordering, and
    //! hashing; `cmp_arith` provides coercing numeric comparison. [`BigInt`]
    //! represents arbitrary-precision integers.
    //! [`ConvError`] records the nested decode path, and [`ConvErrorKind`]
    //! provides its structured reason.
    //!
    //! [`TermBuilder`] is the opaque sink passed to a hand-written [`Encode`]
    //! implementation. Most protocol types should derive `Encode`; transparent
    //! wrappers can implement it by delegating to their inner value.
    //!
    //! [`Inspect`] (`#[derive(Inspect)]`) renders typed service state as a map
    //! for `sys:get_state/1`, with `#[inspect(redact)]` fields hidden behind
    //! `'$redacted'`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub use dreamvm_nif::traits::{Decode, DecodeRef, Encode, Inspect};
    #[cfg(feature = "term-heap-kernel-migration")]
    pub use dreamvm_nif::{Decode, Encode};
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub use dreamvm_nif::{
        BeamException, BigInt, ByteList, Bytes, ConvError, ConvErrorKind, ConvErrorPathSegment,
        ExceptionClass, IoData, OwnedTerm, TermBuilder, TermRef,
    };
    #[cfg(feature = "term-heap-kernel-migration")]
    pub use dreamvm_nif::{BeamException, BigInt, Bytes, ConvError, ExceptionClass, OwnedTerm};
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub use dreamvm_nif_derive::{
        NativeDecode as Decode, NativeDecodeRef as DecodeRef, NativeEncode as Encode,
        NativeInspect as Inspect,
    };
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
    //! Its `reply_in_env` method is only for a raw envelope classified inside
    //! an in-scheduler native call.
    //! [`Dest`] and [`IntoDest`] describe destinations inside a VM; off-VM
    //! [`Node`](crate::process::Node) operations use VM-scoped
    //! [`NodeDest`](crate::process::NodeDest) values instead.
    pub use dreamvm_messaging::traits::Request;
    pub use dreamvm_messaging::{
        Delivery, Dest, DestError, DownObject, IntoDest, KernelMask, NodeDownReason, NodeInfo,
        NodeType, ReplyError, ReplyScopeError, ReplyTo, Sig, classify,
    };
    pub use dreamvm_nif_derive::NativeRequest as Request;
}

#[cfg(feature = "beam")]
pub mod env {
    //! Native BIF call contexts.
    //!
    //! **Stability: candidate.** BIF authors receive `&mut dyn `[`EnvOps`]. The
    //! runtime owns the concrete call context; application code neither names
    //! nor constructs it. Every operation is non-suspending. Rust code that
    //! needs to park and resume uses [`Fiber`](crate::process::Fiber).
    //!
    pub use dreamvm_bif_traits::EnvOps;
}

#[cfg(feature = "beam")]
pub mod bif {
    //! Define native functions served through an existing BEAM module.
    //!
    //! **Stability: experimental.** [`macro@bif`] generates registration,
    //! reduction accounting, panic isolation, and the runtime dispatch shim.
    //!
    //! When keeping an unchanged NIF wrapper module, pass the generated
    //! `*_BIF` constants to [`register_nif_interception`]. The declaration is
    //! checked as an exact function set when the VM starts, so a mistyped
    //! module or omitted native function fails before the wrapper is loaded.
    //!
    //! `name`, `arity`, and `cost` are derived when omitted, so the common case
    //! is a bare `#[bif(module = "...")]`. [`macro@bif_module`] hoists the
    //! `module` string too, so a group of functions carries a bare `#[bif]`
    //! and names the module once, giving authoring that reads like a Rustler
    //! NIF.
    //!
    //! A regular BIF names ordinary codec types in its signature. Owned
    //! arguments implement [`Decode`](crate::codec::Decode), borrowed `&str`
    //! and `&[u8]` arguments use [`DecodeRef`](crate::codec::DecodeRef), and the
    //! return value implements [`Encode`](crate::codec::Encode). A conversion
    //! failure raises BEAM's ordinary `badarg` before the body runs.
    //!
    //! Use [`Term`] for an argument or return value when the body deliberately
    //! needs the raw representation. [`decode_arg`] and [`encode_return`] remain
    //! available for dynamic conversions inside that escape hatch.
    //!
    //! Set `wants_env = true` and take
    //! `&mut dyn `[`EnvOps`](crate::env::EnvOps) as the first argument when the
    //! body needs non-suspending VM effects such as send, monitor, or timers.
    //! The call-context trait lives in its own module, [`env`](crate::env),
    //! which carries its stability tier. Long blocking work uses
    //! `schedule = "dirty_cpu"` or `"dirty_io"`; dirty arguments must be owned
    //! and the function takes a trailing [`CancelToken`].
    //!
    //! ```
    //! use dreamvm_native::bif::{CancelToken, Term, bif};
    //! use dreamvm_native::codec::Bytes;
    //! use dreamvm_native::process::atom;
    //!
    //! #[bif(module = "Elixir.MyApp.Native", name = "increment", arity = 1, cost = 1)]
    //! fn increment(value: u64) -> u64 {
    //!     value + 1
    //! }
    //!
    //! #[bif(
    //!     module = "Elixir.MyApp.Native",
    //!     name = "byte_count",
    //!     arity = 1,
    //!     cost = 10,
    //!     schedule = "dirty_cpu"
    //! )]
    //! fn byte_count(bytes: Bytes, cancel: CancelToken) -> Term {
    //!     if cancel.is_cancelled() {
    //!         Term::atom(atom("cancelled"))
    //!     } else {
    //!         Term::int(bytes.as_slice().len() as i64)
    //!     }
    //! }
    //! ```
    //!
    //! ## What the macro generates
    //!
    //! `#[bif]` keeps the function body as a hidden inner function and adds a
    //! dispatch shim, reduction-cost function, metadata constants, panic
    //! isolation, and link-time registration. Synchronous functions decode
    //! just before the call and encode their result on return. Dirty functions
    //! decode owned arguments before handing the body to the blocking pool.
    //!
    //! ## Cancellation
    //!
    //! Dirty work is cooperative. Poll [`CancelToken::is_cancelled`] at bounded
    //! intervals. Dropping or killing the waiting BEAM process flips the token;
    //! it cannot forcibly stop arbitrary Rust code.
    pub use dreamvm_bif_macro::{bif, bif_module};
    pub use dreamvm_code_server::register_nif_interception;
    pub use dreamvm_error::Exception;
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub use dreamvm_nif::{decode_arg, encode_return};
    pub use dreamvm_resources::cancel::CancelToken;
    pub use dreamvm_term::{ReprView, Term};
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
    //! Async and thread bodies receive [`Delivery`](crate::messaging::Delivery)
    //! values through [`AsyncCtx`] or [`ThreadCtx`]. Both provide `try_recv`
    //! for draining queued work without waiting, and both provide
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
    //! Process bodies return a typed exit result. Default builds use
    //! `ExitReason` and its `ExitReasonExt` constructors. Selected builds use
    //! `SelectedNativeExitSource`, whose `shutdown` and `stop` constructors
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
    //! return only a [`TypedCallReply`] or [`TypedAction`]. Unknown
    //! calls stop with `{bad_call, Request}` by default; unknown casts and info
    //! messages are dropped. Override the matching channel-specific foreign
    //! callback when the service intentionally accepts an open protocol.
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
    //! ### Starting a typed service from BEAM
    //!
    //! A preconstructed Rust value starts through [`ServiceStart::typed`] and
    //! [`Node::spawn_service_once`]. The anonymous
    //! [`Node::spawn_typed_gen_server`] method is the shortest form when no
    //! registration or process policy is needed. To let an Erlang or Elixir
    //! supervisor start the same service through `dreamvm:spawn_native/2,3`,
    //! register a constructor at link time:
    //!
    //! ```
    //! # #[cfg(feature = "beam")]
    //! # mod example {
    //! use dreamvm_native::prelude::*;
    //! use dreamvm_native::process::register_native_typed_gen_server;
    //!
    //! struct Pool;
    //!
    //! impl TypedGenServer for Pool {
    //!     type Calls = NoMessage;
    //!     type Cast = NoMessage;
    //!     type Info = NoMessage;
    //! }
    //!
    //! fn from_beam_args(_capacity: i64) -> Result<Pool, String> {
    //!     Ok(Pool)
    //! }
    //!
    //! register_native_typed_gen_server!(pool, Pool, from_beam_args);
    //! # }
    //! ```
    //!
    //! The macro adds the type atom and constructor to the executable's native
    //! child registry. It does not start a process by itself. The constructor
    //! runs for each `dreamvm:spawn_native(pool, InitArgs)` request and returns
    //! either a fresh service value or an encodable BEAM error term. DREAM
    //! reports a structured `native_init_decode_error` tuple when the argument
    //! does not decode as the constructor's input type.
    //!
    //! A raw [`raw::GenServer`] can opt into the same BEAM-started path with
    //! `raw::register_native_gen_server!`. Its ordinary [`raw::GenServer::init`]
    //! callback receives the `InitArgs` term and controls the raw ETF reply
    //! protocol. Link-time registration is unnecessary when Rust starts the
    //! service through [`ServiceSpec::gen_server`].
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
    pub use dreamvm_host_runtime::AtomTableError;
    pub use dreamvm_host_runtime::HibernateAfter;
    #[cfg(feature = "term-heap-kernel-migration")]
    pub use dreamvm_host_runtime::SelectedNativeExitSource;
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    pub use dreamvm_host_runtime::register_native_typed_gen_server;
    pub use dreamvm_host_runtime::{
        AsyncCtx, AtomInternError, AutoShutdown, CallError, Child, ChildType, DetachedReplyError,
        EvalError, HandleCall, IntoNodeDest, Modules, MultiCallOutcome, NoMessage, Node, NodeDest,
        NodeDestError, PendingWorkLimit, PendingWorkLimitError, PendingWorkLimits,
        ProcessEffectError, ProcessHandle, ProcessHome, ProcessLimit, ProcessLimitError,
        ProcessMonitor, ProcessSpec, RecvTimeout, ReferenceMintError, RegisteredNameOwner,
        ResolveError, RestartType, SendError, ServiceContext, ServiceSpec, ServiceStart, Shutdown,
        SpawnError, SpecError, SupervisorChild, SupervisorChildCounts, SupervisorChildStartError,
        SupervisorChildStatus, SupervisorHandle, SupervisorOperationError, SupervisorSpec,
        SupervisorStartError, SupervisorStrategy, ThreadCtx, TryRecvError, TypedAction,
        TypedCallReply, TypedDeferredReply, TypedGenServer, TypedHibernate, WaitError, calls,
    };
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub use dreamvm_host_runtime::{ExitReason, ExitReasonExt};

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
            Call, CallReply, CastReply, Context, ContinueReply, EffectError, GenServer, Hibernate,
            InfoReply, ReplyError, ReplyTo, SysReply, SystemMessage, TermConversionError, Timeout,
        };
        #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
        pub use dreamvm_host_runtime::{
            NativeFiber, register_native_fiber, register_native_gen_server,
        };
        pub use erly_etf::Term as EtfTerm;
    }
}

#[cfg(feature = "beam")]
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
    //! ```
    //!
    //! # Generated API
    //!
    //! Plain `#[import]` generates an async wrapper with the declared name plus
    //! explicit `_blocking` and `_fiber` wrappers. Each takes a timeout and
    //! uses an isolated BEAM process through [`Node`](crate::process::Node).
    //! `#[import(inline)]` generates only the declared function and requires an
    //! [`EnvImportHost`], constructed from a BIF body's
    //! [`EnvOps`](crate::env::EnvOps) call context. Every wrapper returns
    //! `Result<T, `[`ImportError`]`>`. The macro also registers each target for
    //! boot and reload validation.
    //!
    //! Dropping an async call or exiting a waiting fiber cancels its isolated
    //! helper process. Inline imports instead share the current BEAM process
    //! and return [`ImportError::InlineSuspended`] if the callee tries to
    //! suspend.
    //!
    //! Import targets are checked when the VM starts. A loaded module that is
    //! missing an imported export fails boot. A module that is not loaded yet
    //! is checked when it loads, and the generated wrapper reports
    //! [`ImportError`] if the target is unavailable when called. Strict mode
    //! additionally rejects a reload that would remove an imported export.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub use dreamvm_messaging::EnvImportHost;
    pub use dreamvm_nif::ImportError;
    pub use dreamvm_nif_derive::native_beam_module as beam_module;
}

#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
pub mod config {
    //! Read the live BEAM application environment through typed accessors.
    //!
    //! **Stability: experimental.**
    //!
    //! [`macro@app_env`] turns `#[env]` signatures into typed
    //! `application:get_env/2` readers. Call them from a native BIF that requests
    //! [`EnvOps`](crate::env::EnvOps). Each call reads the live application
    //! environment; it does not cache values.
    //!
    //! ```
    //! use dreamvm_native::bif::{Exception, Term, bif};
    //! use dreamvm_native::config::{AppEnvError, app_env};
    //! use dreamvm_native::env::EnvOps;
    //! use dreamvm_native::process::atom;
    //!
    //! #[app_env("my_app")]
    //! mod config {
    //!     #[env]
    //!     pub fn pool_size() -> u64;
    //! }
    //!
    //! #[bif(
    //!     module = "Elixir.MyApp.Native",
    //!     name = "pool_size",
    //!     arity = 0,
    //!     cost = 1,
    //!     wants_env = true
    //! )]
    //! fn pool_size(env: &mut dyn EnvOps) -> Result<u64, Exception> {
    //!     config::pool_size(env).map_err(|error| match error {
    //!         AppEnvError::Undefined { .. } => Exception::error(Term::atom(atom("undefined"))),
    //!         AppEnvError::Decode { .. } => Exception::error(Term::atom(atom("bad_config"))),
    //!         AppEnvError::Lookup { .. } => Exception::error(Term::atom(atom("config_unavailable"))),
    //!     })
    //! }
    //! ```
    //!
    //! # Generated API
    //!
    //! Each `#[env]` declaration becomes a function with the same visibility
    //! and name. The generated function takes `&mut dyn EnvOps` and returns
    //! `Result<T, AppEnvError>`, where `T` is the declaration's return type.
    //! The macro also registers the application and key for boot diagnostics.
    //!
    //! Accessors return [`AppEnvError::Undefined`] for an unset key,
    //! [`AppEnvError::Decode`] when the BEAM value does not match the declared
    //! Rust type, and [`AppEnvError::Lookup`] when the VM cannot read the live
    //! application environment.
    pub use dreamvm_nif::{AppEnvError, AppEnvLookupError};
    pub use dreamvm_nif_derive::native_app_env as app_env;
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
/// `imports`, and `config`.
///
/// Stability: each item keeps its home module's tier (`candidate` or
/// `experimental`); both may change before 1.0.
pub mod prelude {
    pub use crate::codec::{Bytes, Decode, Encode, OwnedTerm};
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub use crate::codec::{ByteList, DecodeRef, TermRef};
    #[cfg(feature = "beam")]
    pub use crate::embed::DistributedSpawnCleanupLimit;
    // `VmConfigNodeExt` carries `named_node`, which the embedding docs tell
    // readers to call on a `VmConfig`. Without it in scope the call fails to
    // compile, so it belongs beside `VmConfig` rather than one module away.
    #[cfg(feature = "beam")]
    pub use crate::embed::VmConfigNodeExt;
    pub use crate::embed::{AtomLimit, ShutdownError, ShutdownOutcome, Vm, VmConfig};
    pub use crate::messaging::{Delivery, DownObject, Request};
    #[cfg(feature = "term-heap-kernel-migration")]
    pub use crate::process::SelectedNativeExitSource;
    pub use crate::process::{
        Atom, HandleCall, NoMessage, Node, NodeName, PendingWorkLimits, Pid, ProcessHandle,
        ProcessLimit, ProcessSpec, ServiceContext, ServiceSpec, TypedAction, TypedCallReply,
        TypedGenServer, atom, calls,
    };
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub use crate::process::{ExitReason, ExitReasonExt};
}
