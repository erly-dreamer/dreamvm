//! Rust SDK for embedding DREAM and running Rust services as BEAM processes.
//!
//! Most applications depend only on this crate. [`prelude`] contains the common
//! protocol, service, process, and VM types; named modules contain specialized
//! APIs such as resources, typed BEAM imports, BIF authoring, and runtime
//! bundles.
//!
//! ## Start a VM
//!
//! A VM with no configured code path can run native Rust processes:
//!
//! ```no_run
//! use dreamvm::prelude::*;
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let vm = Vm::start_blocking(VmConfig::new())?;
//!     println!("started {}", vm.node().name());
//!     assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
//!     Ok(())
//! }
//! ```
//!
//! [`VmConfig::new`](crate::embed::VmConfig::new) starts with an empty
//! BEAM code path even when the `beam-core` Cargo feature is enabled. Add a
//! `RuntimeBundle` or filesystem library directories when the VM should load
//! Erlang, Elixir, Gleam, or application modules.
//!
//! ## Define a typed service
//!
//! Typed requests let Rust callers and BEAM code share the same protocol:
//!
//! ```no_run
//! use dreamvm::prelude::*;
//!
//! #[derive(Encode, Decode, Request)]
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
//! Elixir code can all use that term protocol. Typed callbacks are synchronous
//! and run on a scheduler thread, so keep them short.
//!
//! ## Choose an API
//!
//! - [`codec`] converts Rust values to and from BEAM terms. Use
//!   [`Bytes`](crate::codec::Bytes) for binaries; `Vec<u8>` encodes as a BEAM
//!   list.
//! - [`messaging`] provides typed requests, deliveries, and reply capabilities.
//! - [`process`] provides typed services, supervision, and async,
//!   scheduler-fiber, and bounded OS-thread process homes.
//! - [`embed`] runs DREAM inside a Rust program.
//! - [`resources`] stores shared Rust state behind BEAM resource handles.
//! - [`introspection`] reads process and memory information.
//! - [`imports`] calls BEAM functions from Rust through typed wrappers.
//!
//! With the default `full` feature (`beam-core`, `cluster`, `tls`), the [`bif`]
//! module adds BEAM-callable Rust function authoring and [`embed`] runs a VM as
//! a named node (`NamedVm`, `VmCluster`) that Erlang, Elixir, and other DREAM
//! nodes connect to over TCP or TLS (and multi-stream QUIC when `quic` is
//! enabled).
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
//! Call [`Vm::stop`](crate::embed::Vm::stop) or
//! [`Vm::stop_blocking`](crate::embed::Vm::stop_blocking) for a bounded
//! graceful drain. Dropping `Vm` performs immediate teardown instead. The
//! explicit `*_blocking` methods are for ordinary OS threads; prefer the async
//! sibling in async code.
//!
//! ## Features
//!
//! The default `full` feature includes BEAM execution, clustering, TLS, and
//! every process home. Four primary profiles select only the capabilities a
//! binary requires:
//!
//! ```toml
//! # 1. Pure-Rust local supervised actors (0 BEAM bytecode, 0 JIT, 0 C deps)
//! dreamvm = { version = "0.1", default-features = false, features = ["actors"] }
//!
//! # 2. Multi-node distributed pure-Rust actors (TCP Erlang dist + supervision)
//! dreamvm = { version = "0.1", default-features = false, features = ["actors", "cluster"] }
//!
//! # 3. Minimal embedded / sandboxed BEAM interpreter (CoreVm isolates, 0 Tokio)
//! dreamvm = { version = "0.1", default-features = false, features = ["beam-core"] }
//!
//! # 4. Full OTP + Elixir + Cranelift JIT + mTLS + Rustler SDK (default)
//! dreamvm = "0.1"
//! ```
//!
//! Canonical identity types such as [`Port`](crate::process::Port) remain
//! available across all profiles for shared protocol types.
//!
//! ## Guides
//!
//! - [Coming from Rust](https://github.com/dreamvm/dreamvm/blob/main/docs/guides/coming-from-rust.md)
//!   introduces services, process homes, ownership, and testing.
//! - [Embedding DREAM](https://github.com/dreamvm/dreamvm/blob/main/docs/reference/rust-sdk/embedding.md) covers runtime
//!   bundles, multiple VMs, and shutdown.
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

#[cfg(not(any(feature = "actors", feature = "beam-core", feature = "dev-reload")))]
compile_error!("enable at least one profile feature such as `actors`, `beam-core`, or `full`");

extern crate self as dreamvm;
#[doc(hidden)]
extern crate self as dreamvm_native;

/// Implementation paths used by macros re-exported through this facade.
///
/// These paths are not part of the author API. Macros use them so generated
/// code needs only the SDK dependency.
#[doc(hidden)]
pub mod __private {
    pub use dreamvm_core_bif as core_bif;
    pub use dreamvm_core_heap as core_heap;
    pub use dreamvm_core_word as core_word;
    pub use dreamvm_host_runtime as host_runtime;
    #[cfg(feature = "dev-reload")]
    pub use dreamvm_host_runtime::dev_reload;
    pub use dreamvm_nif as nif;
    pub use dreamvm_nif::core_codec::{
        BifCtxSink, CachedAtomKey, FlatMapFieldCache, TurnByteScratch,
    };
    pub use dreamvm_resources as resources;
    pub use erly_symbols as symbols;
    pub use inventory;
    #[cfg(feature = "tokio")]
    pub use tokio;
}

/// Register a typed Rust service that BEAM application code can start.
///
/// `type_name` is an exact atom name matched by
/// `dreamvm:spawn_native(Type, Arguments, Name)`. The constructor borrows a
/// decoded initialization value and returns the ordinary [`process::ServiceSpec`].
/// Choose a unique type name in the executable. Keep this synchronous
/// constructor short; use `ServiceSpec::typed_async` for asynchronous
/// initialization. Its specification must own everything needed after that
/// call. `Name` from BEAM overrides any registration in the specification.
///
/// ```no_run
/// use dreamvm::prelude::*;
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
/// dreamvm::register_service!("counter", counter);
/// ```
#[cfg(feature = "beam-core")]
#[macro_export]
macro_rules! register_service {
    ($type_name:literal, $constructor:path) => {
        $crate::__private::inventory::submit! {
            $crate::__private::host_runtime::CompiledNativeChildRegistration {
                name: $type_name,
                prepare: |slab, atoms, resources, nodes, local_node, creation| {
                    $crate::__private::host_runtime::prepare_registered_service(
                        slab, atoms, resources, nodes, local_node, creation, $constructor,
                    )
                },
            }
        }
    };
}

/// Construct a compile-time-bounded [`Mfa`](crate::process::Mfa) (`mfa!("Elixir.Enum", "join", 2)`).
#[macro_export]
macro_rules! mfa {
    ($module:expr, $function:expr, $arity:expr $(,)?) => {{
        let __arity: u32 = $arity;
        ::core::assert!(__arity <= 255, "BEAM MFA arity must be in 0..=255");
        $crate::__private::symbols::Mfa::new(
            $crate::__private::symbols::Atom::known($module),
            $crate::__private::symbols::Atom::known($function),
            __arity,
        )
    }};
}

mod fixed_atom {
    /// Construct an atom whose name is fixed in the program.
    ///
    /// The static lifetime keeps runtime-selected names on the VM-scoped
    /// [`Node::intern_atom`](crate::process::Node::intern_atom) path. As with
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
    //! `#[term(tuple)]` selects a tagged tuple, and the default for a struct
    //! with named fields is a map. `Vec<u8>` follows generic list encoding;
    //! use [`Bytes`] when the protocol expects a binary. [`OwnedTerm`] carries
    //! an arbitrary detached term across threads or suspension. [`BigInt`]
    //! represents integers outside Rust's primitive ranges.
    //!
    //! [`Encode`] writes a value directly into a [`TermSink`] and returns the
    //! root [`RawWord`]. [`Decode`] reads a value from a [`TurnDecoder`]
    //! borrowed for one decoding turn, so `&str` and `&[u8]` fields can borrow
    //! binary payloads without copying. Most protocol types should derive
    //! both traits; a manual implementation uses the same sink and decoder
    //! vocabulary as the derives. Failures are reported as [`EncodeError`] and
    //! [`DecodeError`].
    //!
    //! ```
    //! use dreamvm::codec::{Bytes, Decode, Encode};
    //!
    //! #[derive(Encode, Decode)]
    //! #[term(tuple)]
    //! struct Upload {
    //!     name: String,
    //!     body: Bytes,
    //! }
    //! # let _ = Upload { name: String::new(), body: Bytes::from(vec![1, 2, 3]) };
    //! ```
    pub use dreamvm_core_word::{BrandWord, RawWord};
    pub use dreamvm_nif::core_codec::{
        BeamCohortEncode, BeamDecode as Decode, BeamEncode as Encode,
        CoreDecodeError as DecodeError, CoreEncodeError as EncodeError, DecodeFailure, TermSink,
        TurnDecoder, encode_to_bif_ctx,
    };
    pub use dreamvm_nif::{
        BeamException, BigInt, ByteList, Bytes, ConvError, ExceptionClass, OwnedTerm,
    };
    pub use dreamvm_nif_derive::{NativeDecode as Decode, NativeEncode as Encode};
}

pub mod messaging {
    //! Typed mailbox protocols and reply capabilities.
    //!
    //! **Stability: experimental.** This vocabulary may change before 1.0.
    //!
    //! [`Request`] and its `#[reply(T)]` derive associate a call shape with its
    //! reply type. A receive-loop process gets each mailbox message as a
    //! [`Delivery`]: a typed call carrying its [`ReplyTo`] capability, a cast,
    //! an info message, a trapped exit, a monitor notification with its
    //! [`DownObject`], or a foreign term that did not decode as the expected
    //! type. Exit and down reasons keep the exact
    //! [`OwnedTerm`](crate::codec::OwnedTerm). Answer a
    //! `ReplyTo` through the receiving process context or a
    //! [`Node`](crate::process::Node).
    //!
    //! System messages that do not decode as the expected type arrive
    //! classified: `net_kernel:monitor_nodes/2` notifications as
    //! `Delivery::NodeUp` and `Delivery::NodeDown` with their [`NodeInfo`],
    //! [`NodeType`], and [`NodeDownReason`], `pg` group changes as
    //! `Delivery::PgJoin` and `Delivery::PgLeave`, and a trapped OS signal as
    //! `Delivery::Signal`.
    pub use dreamvm_host_runtime::{
        Delivery, DownObject, NodeDownReason, NodeInfo, NodeType, ReplyTo,
    };
    pub use dreamvm_nif::types::Request;
    pub use dreamvm_nif_derive::NativeRequest as Request;
}

#[cfg(feature = "beam-core")]
pub mod bif {
    //! Define Rust functions that BEAM code calls as native functions.
    //!
    //! **Stability: experimental.** [`macro@bif`] generates registration and
    //! the dispatch shim. The runtime owns reduction accounting and panic
    //! isolation.
    //!
    //! Declare the BEAM `arity` explicitly: the Rust callback takes the call
    //! context and an argument slice rather than one parameter per BEAM
    //! argument. `name` defaults to the Rust function name, and `cost`
    //! defaults to one reduction. [`macro@bif_module`] supplies the module
    //! name for a group of declarations.
    //!
    //! A stateless callback receives a [`BifCtx`] and its [`BifVal`]
    //! arguments and returns a [`BifRet`]. A callback that needs VM services
    //! such as ETS or resources takes a [`BifEnv`] (also available under its
    //! lower-layer name [`CoreBifEnv`]) instead. With [`BifEnvDecode`] in
    //! scope, `env.decode::<T>(args[0])` decodes an argument into any owned
    //! [`Decode`](crate::codec::Decode) type and `env.encode(&value)` encodes a
    //! Rust result onto the calling process's heap.
    //!
    //! ```
    //! use dreamvm::bif::{BifCtx, BifRet, BifVal, bif};
    //!
    //! #[bif(module = "native_example", arity = 1)]
    //! fn identity<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    //!     BifRet::ok(args[0])
    //! }
    //! ```
    //!
    //! Decode a nested argument and encode the result with the codec:
    //!
    //! ```
    //! use dreamvm::bif::{BifEnvDecode, BifErr, BifRet, BifVal, CoreBifEnv, bif};
    //!
    //! /// `native_example:sum_pair({Label, {A, B}})` answers `A + B`.
    //! #[bif(module = "native_example", arity = 1)]
    //! fn sum_pair<'ctx, 'call, 'vm>(
    //!     env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    //!     args: &[BifVal<'call>],
    //! ) -> BifRet<'call> {
    //!     let Ok((_label, (a, b))) = env.decode::<(String, (i64, i64))>(args[0]) else {
    //!         return BifRet::err(BifErr::BadArg);
    //!     };
    //!     match env.encode(&(a + b)) {
    //!         Ok(sum) => BifRet::ok(sum),
    //!         Err(_) => BifRet::err(BifErr::SystemLimit),
    //!     }
    //! }
    //! ```
    //!
    //! When keeping an unchanged NIF wrapper module, pass the generated
    //! `*_BIF` constants to [`register_nif_interception`]. The declaration is
    //! checked as an exact function set when the VM starts, so a mistyped
    //! module or omitted native function fails before the wrapper is loaded.
    pub use dreamvm_bif_macro::{bif, bif_module};
    pub use dreamvm_core_bif::{BifCtx, BifErr, BifRet, BifVal, CoreBifEnv};
    pub use dreamvm_core_code::register_nif_interception;
    pub use dreamvm_nif::core_codec::{BifEnv, BifEnvDecode};
    pub use dreamvm_nif::typed_bif::TypedBifRaiseError;
}

pub mod embed {
    //! Run one or more local DREAM VMs inside a Rust application.
    //!
    //! **Stability: experimental.** This API may change before 1.0.
    //!
    //! [`Vm::start`] boots a VM from a [`VmConfig`]. The builder configures the
    //! node name, scheduler topology, OS-thread ceiling, shutdown drain timeout,
    //! the VM's isolated [`BeamEnvironment`], and its [`ChildCommandPolicy`].
    //! [`ProcessLimit`] and [`AtomLimit`] bound live processes and atoms with
    //! the ranges `erl +P` and `erl +t` accept; a value outside them is a
    //! [`LimitError`].
    //! BEAM-capable builds also accept runtime and application bundles,
    //! library directories, raw `.beam` bytes, and the `erl`-style command line
    //! that `init:get_argument/1` and `init:get_plain_arguments/0` report.
    //! [`Vm::node`] returns its [`Node`](crate::process::Node) handle, and
    //! [`Vm::stop`] runs the bounded drain and reports a [`ShutdownOutcome`],
    //! which is `Halted { status }` when BEAM code stopped the VM with
    //! `init:stop/1` or `halt/1`.
    //!
    //! # Examples
    //!
    //! ```no_run
    //! use dreamvm::prelude::*;
    //!
    //! fn main() -> Result<(), Box<dyn std::error::Error>> {
    //!     let vm = Vm::start_blocking(VmConfig::new())?;
    //!     let node = vm.node().clone();
    //!     // Give `node` to host threads or tasks which need to reach the VM.
    //!     assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    //!     drop(node);
    //!     Ok(())
    //! }
    //! ```
    //!
    //! `Node` clones are non-owning. They remain valid values after shutdown,
    //! but operations which need the stopped VM return a typed `VmStopped`
    //! error.
    //!
    //! The Cargo feature selects which capabilities can be configured; the
    //! [`VmConfig`] selects what each VM actually loads. A fresh config has an
    //! empty code path and is ready for native Rust processes.
    //! [`BootError`] has the same matchable shape in native-only and
    //! feature-unified builds. [`BootError::Runtime`] carries a
    //! [`SchedulerRuntimeError`]; [`BootError::Beam`] carries an opaque
    //! [`BeamBootError`] whose [`BeamBootStage`] classifies the failure and
    //! whose accessors return the typed source, such as a [`BootExecError`].
    //!
    //! With the `cluster` feature, the `distribution` module runs a VM as a named
    //! node that other Erlang nodes connect to.
    //!
    //! [`core`] holds the lower VM owner that [`Vm`] is built on.
    /// Why the `kernel` application's keys could not be loaded, from
    /// [`BeamBootError::as_kernel_application_source`].
    #[cfg(feature = "beam-core")]
    pub use dreamvm_core_code::AppKeysLoadError;
    pub use dreamvm_host_runtime::boot_error::{BootExecError, SchedulerRuntimeError};
    #[cfg(feature = "beam-core")]
    pub use dreamvm_host_runtime::{
        ApplicationBundle, ApplicationBundleError, EmbeddedApplication, EmbeddedArchive,
        EmbeddedFileType, RuntimeArchiveError, RuntimeBundle, RuntimeBundleError, RuntimeProfile,
    };
    pub use dreamvm_host_runtime::{
        AtomLimit, BeamBootError, BeamBootStage, BeamEnvironment, BeamEnvironmentError, BootError,
        ChildCommandInstallError, ChildCommandPolicy, ChildCommandPolicyError,
        DEFAULT_SLICE_REDUCTIONS, LimitError, MAX_SCHEDULERS, ProcessLimit, SchedulerTopology,
        SchedulerTopologyError, ShutdownError, ShutdownOutcome, SliceBudgetHandle, SlicePolicy,
        SlicePolicyError, Vm, VmConfig,
    };

    pub mod core {
        //! The lower VM owner beneath [`Vm`](super::Vm).
        //!
        //! **Stability: experimental.**
        //!
        //! [`CoreVm`] boots from a [`CoreVmConfig`] or [`CoreVmBuilder`] and hands
        //! out a [`CoreNode`](crate::process::CoreNode) instead of the typed
        //! [`Node`](crate::process::Node). Prefer [`Vm`](super::Vm) unless a test
        //! or runtime integration needs that lower layer directly.
        pub use dreamvm_host_runtime::{
            CoreBootError, CoreSliceBudgetHandle, CoreSlicePolicy, CoreSlicePolicyError, CoreVm,
            CoreVmBuilder, CoreVmConfig, DEFAULT_SLICE_REDUCTIONS,
        };
        #[cfg(feature = "beam-core")]
        pub use dreamvm_host_runtime::{
            CoreSimVm, PrevalidatedBootImage, SnapshotCaptureError, SnapshotDecodeError, SnapshotVm,
        };
    }
}

#[cfg(feature = "beam-core")]
pub mod sandbox {
    //! Run untrusted or multi-tenant BEAM workloads inside capability-gated isolates.
    //!
    //! **Stability: experimental.** Capability policies, quota fields, and bridge types may
    //! change before 1.0.
    //!
    //! A [`SnapshotVm`] configured with [`IsolateConfig`] executes in [`VmProfile::SandboxedIsolate`]
    //! mode:
    //! - **Immutable shared boot state:** multiple isolates share one [`PrevalidatedBootImage`]
    //!   (`FrozenAtomBase`, `BytecodeStream`, `SPACE_LITERAL`, and `.rodata` `OldSpace` actor
    //!   slices) zero-copy while keeping private inline-cache side-tables and a bounded
    //!   per-isolate atom delta.
    //! - **Hard memory and CPU fuel bounds:** [`IsolateMemoryQuota`] bounds heap, off-heap
    //!   binaries, ETS tables/bytes, live processes, and mailbox depth without aborting the
    //!   host process, and [`IsolateFuelBudget`] / [`IsolateSchedulerPool`] preempt execution at
    //!   reduction boundaries ([`IsolateOutcome::FuelExhausted`]).
    //! - **Default-deny I/O realm:** [`VirtualIoRealm`] blocks host filesystem, network, OS
    //!   subprocess ports, and dynamic NIF loading unless explicitly granted via [`VfsProvider`],
    //!   [`SocketProvider`], [`PortCapability`], [`ClockEntropyProvider`], and [`CodeLoadPolicy`],
    //!   recording structured CBOR events to an [`AuditSink`].
    //! - **Cross-isolate value channels:** [`IsolateBridge`] transfers terms strictly by value
    //!   between [`IsolateEndpoint`] handles under an explicit byte ceiling, resolving private
    //!   delta atoms by UTF-8 name on the receiver.
    //!
    //! ```
    //! use dreamvm::sandbox::{
    //!     CborVecAuditSink, ExhaustionPolicy, IsolateConfig, IsolateId, IsolateMemoryQuota,
    //!     SnapshotVm, VirtualIoRealm,
    //! };
    //!
    //! let audit = CborVecAuditSink::new();
    //! let cfg = IsolateConfig::new(IsolateId(1))
    //!     .with_memory_quota(IsolateMemoryQuota {
    //!         max_total_bytes: 16 * 1024 * 1024,
    //!         on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
    //!         ..IsolateMemoryQuota::default()
    //!     })
    //!     .with_io_realm(VirtualIoRealm::strict_pure())
    //!     .with_audit_sink(audit);
    //! let isolate = SnapshotVm::new_sandboxed_isolate(cfg)?;
    //! assert_eq!(isolate.isolate_id(), Some(IsolateId(1)));
    //! # Ok::<(), Box<dyn std::error::Error>>(())
    //! ```
    #[cfg(feature = "crypto")]
    pub use dreamvm_host_runtime::sign_beam_ed25519;
    pub use dreamvm_host_runtime::{
        AuditEvent, AuditRecord, AuditSink, BoundedMemFs, CapabilityChannel, CborVecAuditSink,
        ClockEntropyProvider, CodeLoadPolicy, ExhaustionPolicy, IpCidr, IsolateBridge,
        IsolateBridgeError, IsolateConfig, IsolateEndpoint, IsolateExitReason, IsolateFuelBudget,
        IsolateId, IsolateMemoryQuota, IsolateMemorySnapshot, IsolateOutcome, IsolateSchedulerPool,
        PortCapability, PrevalidatedBootImage, SignedCodeVerifier, SnapshotCaptureError,
        SnapshotDecodeError, SnapshotVm, SocketProvider, VfsProvider, VirtualDuplexPipe,
        VirtualIoRealm, VirtualPipeRegistry, VirtualPortRegistry, VmProfile,
        attach_signed_beam_envelope,
    };
}

#[cfg(feature = "cluster")]
pub mod distribution {
    //! Run a VM as a distributed Erlang node.
    //!
    //! **Stability: experimental.** This API may change before 1.0.
    //!
    //! A [`NamedVm`] is a [`Vm`](crate::embed::Vm) running under a node name
    //! such as `app@127.0.0.1`. It registers that name with EPMD and accepts
    //! connections, so Erlang and Elixir nodes and other DREAM VMs can link to,
    //! monitor, call, and send to its processes. A [`VmCluster`] starts several
    //! named VMs in one process, connected to each other over a private EPMD:
    //!
    //! ```
    //! use dreamvm::distribution::{VmCluster, VmClusterConfig};
    //! use dreamvm::prelude::*;
    //!
    //! #[tokio::main]
    //! async fn main() -> Result<(), Box<dyn std::error::Error>> {
    //!     let alpha = NodeName::parse("alpha@127.0.0.1")?;
    //!     let beta = NodeName::parse("beta@127.0.0.1")?;
    //!     let cluster = VmCluster::start(
    //!         VmClusterConfig::new("development-cookie")
    //!             .node(alpha.clone(), VmConfig::new())
    //!             .node(beta.clone(), VmConfig::new()),
    //!     )
    //!     .await?;
    //!
    //!     let a = cluster.member(&alpha).expect("declared member");
    //!     assert_eq!(a.connected_nodes(), [beta]);
    //!
    //!     for (_name, outcome) in cluster.stop().await {
    //!         assert_eq!(outcome?, ShutdownOutcome::Drained);
    //!     }
    //!     Ok(())
    //! }
    //! ```
    //!
    //! A single node joins the EPMD other nodes on the host use:
    //!
    //! ```no_run
    //! use dreamvm::distribution::{NamedNodeConfig, NamedVm};
    //! use dreamvm::prelude::*;
    //!
    //! fn main() -> Result<(), Box<dyn std::error::Error>> {
    //!     let name = NodeName::parse("app@127.0.0.1")?;
    //!     let vm = NamedVm::start_blocking(
    //!         VmConfig::new(),
    //!         NamedNodeConfig::new(name, "secret-cookie"),
    //!     )?;
    //!     println!("{} listening on {}", vm.name(), vm.listen_addr());
    //!     assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    //!     Ok(())
    //! }
    //! ```
    //!
    //! BEAM code on a named VM sees `node()`, `nodes()`, and remote pids as on
    //! an `erl -name` node. [`NamedNodeConfig`] sets the cookie, the EPMD
    //! [`EpmdStrategy`] and address, the listener, hidden-node mode,
    //! `net_ticktime`, TLS through `NodeTlsConfig` (also exported as
    //! `CoreTlsConfig` with `tls`), multi-stream QUIC through
    //! `NodeQuicConfig` (`quic`), and per-peer cookies.
    //! [`VmNodeExt::named_node_epmd`] reports the EPMD address a running VM
    //! registered with and its [`EpmdOwnership`]. [`NamedVm::stop`] and
    //! [`VmCluster::stop`] close the listener and peer connections and release
    //! the name before the VM drains.
    //!
    //! A start failure is a [`NamedNodeError`] carrying the VM's
    //! [`BootError`](crate::embed::BootError), an [`EpmdStartError`], or a
    //! [`CoreNodeError`] from the listener or EPMD registration. A cluster
    //! failure is a [`VmClusterError`] that names the member or the pair of
    //! members that did not connect.
    pub use dreamvm_cluster::{CoreNodeError, EpmdOwnership, EpmdStartError, EpmdStrategy};
    #[cfg(feature = "quic")]
    pub use dreamvm_cluster::{CoreQuicConfig, NodeQuicConfig, QuicDistStats, QuicTransportTuning};
    #[cfg(feature = "tls")]
    pub use dreamvm_cluster::{CoreTlsConfig, CoreTlsVerifyMode, NodeTlsConfig};
    pub use dreamvm_host_runtime::embedded::{
        NamedNodeConfig, NamedNodeError, NamedVm, VmCluster, VmClusterConfig, VmClusterError,
        VmNodeExt,
    };
}

pub mod process {
    //! Services, supervision, and native process homes.
    //!
    //! **Stability: experimental.** Typed services plus the async, thread, and
    //! fiber process tiers are available and still evolving.
    //!
    //! [`Node`] spawn methods return a [`ProcessHandle`]. Call, cast, or send
    //! through the handle directly, or give the `Node` that created it any
    //! [`IntoNodeDest`] destination: a handle, a registered name as an
    //! [`Atom`] or `&str`, an `(Atom, NodeName)` pair, or a [`NodeDest`] for
    //! OTP's `{global, Name}` and `{via, Module, Name}` forms. A `global` or
    //! `via` name resolves through `Module:whereis_name/1` on each use; a send
    //! waits at most [`RESOLVE_TIMEOUT`] for that lookup.
    //!
    //! Errors follow what Erlang code observes. A send to a dead pid succeeds
    //! and a send to an unregistered name fails, so send and cast report
    //! [`SendError`]. A call reports [`CallError`], including the server's exit
    //! reason when it goes down first. Every call takes an explicit
    //! [`Duration`](std::time::Duration) timeout. [`Node::multi_call`] calls
    //! several destinations under one deadline and returns a
    //! [`MultiCallOutcome`] for each. [`ProcessHandle::wait`] returns the exit
    //! reason as an [`OwnedTerm`](crate::codec::OwnedTerm) or a [`WaitError`].
    //! A handle from another VM is rejected with [`NodeDestError`] rather than
    //! routed by its pid number.
    //!
    //! ## Receive-loop processes
    //!
    //! Use [`ProcessSpec`] for a native process that is better expressed as a
    //! receive loop than a gen server callback. `async_task` runs on Tokio,
    //! `thread` runs on an admission-controlled OS thread, and `fiber` (with
    //! the `fiber` feature) runs on a VM-owned coroutine stack in the scheduler.
    //! Each has a pid, mailbox, links, monitors, and supervision behavior.
    //! [`AsyncProcessSpec`], [`ThreadProcessSpec`], and (when `fiber` is
    //! enabled) `FiberProcessSpec` name the resulting spec types when an
    //! application needs a return type or a reusable supervisor factory:
    //!
    //! ```
    //! use dreamvm::prelude::*;
    //! use dreamvm::process::{AsyncProcessSpec, Child};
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
    //! Async and thread bodies receive [`Delivery`](crate::messaging::Delivery)
    //! values through [`AsyncCtx`] or [`ThreadCtx`]; `recv_timeout` returns
    //! [`RecvTimeout`] when the deadline passes, and `try_recv` returns
    //! [`TryRecvError`] instead of waiting. The same contexts link, unlink,
    //! monitor ([`ProcessMonitor`]), send exit signals, and start or cancel
    //! timers, reporting [`ProcessEffectError`]. With `fiber` enabled, a fiber
    //! body receives a `Fiber` with straight-line `recv`, `recv_timeout`,
    //! `sleep`, link, monitor, and timer operations and returns a [`FiberExit`]
    //! on failure. [`Node::with_process`] runs an async body on the caller's
    //! own task as a real process with an [`AsyncCtx`]; the body may borrow
    //! locals and hold non-`Send` values, and [`ProcessScopeError`] reports why
    //! it returned no value.
    //!
    //! ## Supervision
    //!
    //! Build a [`SupervisorSpec`] and start it with [`Node::spawn_supervisor`].
    //! The returned [`SupervisorHandle`] can start, terminate, restart, and
    //! delete children while the tree is running. [`Child::service`] accepts
    //! the same cloneable [`ServiceSpec`] used by direct starts, whose factory
    //! returns fresh state for the initial process and every restart.
    //! [`Child::process`] asks for a fresh `ProcessSpec` because each spec owns
    //! its body. [`SupervisorStrategy`], [`RestartType`], [`Shutdown`], and
    //! [`SupervisorSpec::intensity`] use the ordinary OTP vocabulary. A spec
    //! that OTP's `supervisor` would reject, or an initial child that fails to
    //! start, returns a [`SpecError`]; earlier children are stopped first.
    //!
    //! ## Typed callbacks
    //!
    //! Implement [`TypedGenServer`], construct a [`ServiceSpec::typed`]
    //! factory, and pass it to [`Node::spawn_service`]: the callbacks speak the
    //! [`codec`](crate::codec), not raw terms. List request types with
    //! [`calls!`](calls), then implement [`HandleCall<R>`](HandleCall) for each
    //! one; its [`Request`](crate::messaging::Request) determines the
    //! [`TypedCallReply`] type. Casts reach `handle_cast` and plain messages
    //! reach `handle_info`. [`NoMessage`] marks an unsupported channel. A
    //! preconstructed value starts once through [`ServiceStart::typed`] and
    //! [`Node::spawn_service_once`]. [`TypedHibernate`] with
    //! [`HibernateAfter`] lets an idle service keep a smaller dormant state.
    //! A callback that needs a BEAM function's result returns
    //! `TypedCallReply::import` or `TypedAction::import`, carrying a
    //! [`TypedImport`], and resumes with the result once the call completes.
    //! [`raw`] hosts `gen_server` callbacks that exchange raw Erlang terms.
    //!
    //! [`Atom`], [`NodeName`], [`Pid`], [`Port`], [`Ref`], and [`Mfa`] are the
    //! canonical identity types the host API speaks. Use [`atom`] for a name
    //! fixed in the program and [`Node::intern_atom`] for a name selected at
    //! runtime; it reports [`AtomInternError`] when the name is too long or the
    //! atom table is full. [`Node::make_ref`] mints a reference, and
    //! [`Node::try_assume_pid_scope`] turns a decoded local [`Pid`] into a
    //! [`ProcessHandle`] or reports [`PidScopeError`].
    //!
    //! ## OS signals
    //!
    //! A VM started with `VmConfig::os_signals(true)` owns the process's OS
    //! signals, as the `erl` emulator does. A process context's `trap_signal`
    //! then delivers each [`OsSignal`] as `Delivery::Signal`,
    //! [`Node::trap_signal`] calls an observer until its [`SignalTrap`] is
    //! dropped, and (with `tokio` enabled) `Node::trap_signal_stream` yields
    //! them as a `SignalStream`. A trapped signal never takes its default
    //! action. Failures are [`TrapSignalError`]s.
    //!
    //! ## Running BEAM code
    //!
    //! [`Node::eval`] runs an exported function in an isolated BEAM process
    //! and reports [`EvalError`]; [`Node::eval_bounded`] bounds cumulative
    //! reductions and idle wait time with [`EntryBudget`] and reports
    //! [`BoundedEvalError`]. [`Node::compile_and_load`] compiles one
    //! Erlang module from source through OTP's scanner, parser, and compiler
    //! and loads it, reporting the failed [`CompileStage`] in a
    //! [`CompileError`]; the OTP `stdlib` and `compiler` applications must be
    //! on the VM's code path. A VM without BEAM execution reports
    //! [`EvalError::Unavailable`], which a compile wraps in
    //! [`CompileError::Eval`].
    //!
    //! [`core`] holds the lower process layer reached through [`Node::core`].
    pub use crate::fixed_atom::atom;
    pub use crate::mfa;
    #[cfg(feature = "beam-core")]
    pub use crate::register_service;
    pub use dreamvm_host_runtime::Dest as FiberDest;
    #[cfg(feature = "fiber")]
    pub use dreamvm_host_runtime::Fiber;
    #[cfg(feature = "tokio")]
    pub use dreamvm_host_runtime::SignalStream;
    pub use dreamvm_host_runtime::{
        AsyncCall, AsyncCallStep, AsyncCtx, AsyncHandleCall, AtomInternError, AutoShutdown,
        BirthMonitorReceipt, BoundedEvalError, CallCons, CallError, CallbackCtx, CallbackError,
        CallbackResult, CallbackScope, Child, ChildType, CompileError, CompileStage, CoreDest,
        CoreFiberCoroutine, CoreFiberCtx, CoreFiberStep, CoreNode, DEFAULT_STACK_BYTES,
        DeferredCallReply, DispatchTypedCalls, EntryBudget, EvalError, FiberApplyError,
        FiberCallError, FiberExit, FiberSendError, Fun, FunArgs, FunControl, HandleCall,
        HibernateAfter, IntoCallbackReturn, IntoNodeDest, IntoServiceInit, IntoStopReason, Modules,
        MultiCallOutcome, NoMessage, Node, NodeDest, NodeDestError, PidScopeError,
        ProcessEffectError, ProcessHandle, ProcessHome, ProcessMonitor, ProcessScopeError,
        ProcessSpec, RESOLVE_TIMEOUT, RecvTimeout, ReferenceMintError, RegisteredNameOwner,
        ResolveError, RestartType, SendError, SerializedServiceContext, ServiceContext,
        ServiceInitContext, ServiceSpec, ServiceStart, Shutdown, SpawnError, SpecError,
        SupervisorChild, SupervisorChildCounts, SupervisorChildStartError, SupervisorChildStatus,
        SupervisorHandle, SupervisorOperationError, SupervisorSpec, SupervisorStrategy, ThreadCtx,
        TryRecvError, TypedAction, TypedCallReply, TypedGenServer, TypedHibernate, TypedImport,
        WaitError, async_calls, calls,
    };
    pub use dreamvm_host_runtime::{OsSignal, SignalTrap, TrapSignalError};
    pub use dreamvm_nif_derive::NativeService as Service;
    pub use erly_symbols::{Atom, AtomError, Mfa, MfaParseError, NodeName, Pid, Port, Ref};

    /// A reusable specification for a process hosted on a Tokio task.
    pub type AsyncProcessSpec = ProcessSpec<dreamvm_host_runtime::home::AsyncTask>;

    /// A reusable specification for a process hosted on a bounded OS thread.
    pub type ThreadProcessSpec = ProcessSpec<dreamvm_host_runtime::home::Thread>;

    /// A reusable specification for a process hosted on a VM-owned fiber stack.
    #[cfg(feature = "fiber")]
    pub type FiberProcessSpec = ProcessSpec<dreamvm_host_runtime::home::Fiber>;

    /// A specification for a stackless state-machine fiber.
    pub type CoroutineProcessSpec = ProcessSpec<dreamvm_host_runtime::home::RawFiber>;

    pub mod raw {
        //! OTP `gen_server` callbacks over raw Erlang terms.
        //!
        //! **Stability: experimental.**
        //!
        //! Implement [`GenServer`] and start it with
        //! [`ServiceSpec::gen_server`](super::ServiceSpec::gen_server) when the
        //! protocol is easier to express as arbitrary terms than as typed
        //! [`codec`](crate::codec) values, for example when porting an Erlang
        //! module's callbacks. Every request, cast, and info message arrives as an
        //! [`EtfTerm`], and each callback answers with the OTP return shapes:
        //! replies, receive [`Timeout`]s, `{continue, Term}`, hibernation, and
        //! stops with any reason term. `sys:suspend/1`, `sys:resume/1`,
        //! `sys:get_status/1`, and `sys:terminate/2` behave as they do for an
        //! Erlang `gen_server`. [`Hibernate`] with
        //! [`ServiceSpec::hibernating_gen_server`](super::ServiceSpec::hibernating_gen_server)
        //! swaps the working state for a smaller dormant form while the service
        //! waits.
        //!
        //! Prefer [`TypedGenServer`](super::TypedGenServer) for a protocol defined
        //! in Rust.
        pub use dreamvm_host_runtime::raw_gen_server::{
            Action, Apply, Call, CallReply, Context, EffectError, EtfTerm, GenServer, Hibernate,
            ReplyError, ReplyTo, SysReply, SystemMessage, TermConversionError, Timeout,
        };
    }

    pub mod core {
        //! The lower process layer reached through [`Node::core`](super::Node::core).
        //!
        //! **Stability: experimental.**
        //!
        //! [`CoreNode`](super::CoreNode) spawns a [`CoreProcessSpec`] or a
        //! [`CoreTypedService`] and returns a [`CoreProcessHandle`]. These types
        //! expose raw pid words and the gen_call reply tag ([`GenCallFrom`]).
        //! Prefer the typed [`Node`](super::Node) API unless a runtime integration
        //! needs this layer.
        pub use dreamvm_host_runtime::{
            CoreAsyncCtx, CoreBirthMonitorReceipt, CoreBoundaryOutcome, CoreCallFuture,
            CoreCallReply, CoreCastAction, CoreDeferredReply, CoreProcessHandle, CoreProcessSpec,
            CoreRecvTimeoutError, CoreRegisterError, CoreScopeError, CoreServiceCtx,
            CoreServiceInitCtx, CoreSpawnError, CoreThreadCtx, CoreTypedService, GenCallFrom,
        };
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
    //! # #[cfg(feature = "beam-core")]
    //! # mod isolated {
    //! use std::time::Duration;
    //! use dreamvm::imports::{ImportError, beam_module};
    //! use dreamvm::process::Node;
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
    //! `#[import(process)]` instead takes a process context and runs in that
    //! original process, without a timeout argument. Its `_prepare` sibling
    //! returns an owned [`ProcessImport<T>`]. Native-only runtimes return
    //! [`ImportError::Unavailable`].
    //!
    //! Every wrapper returns `Result<T, `[`ImportError`]`>`. A target module
    //! or function that is not exported when the wrapper runs is reported
    //! then, as [`ImportError::Undef`].
    pub use dreamvm_nif::imports::ProcessImport;
    pub use dreamvm_nif::{
        BeamExportMismatch, BeamExportVerificationError, BeamModuleImportDeclaration, ImportError,
        registered_beam_module_imports,
    };
    pub use dreamvm_nif_derive::native_beam_module as beam_module;
}

pub mod resources {
    //! Shared Rust state behind a BEAM resource handle.
    //!
    //! **Stability: experimental.** Resource ergonomics are still evolving.
    //!
    //! A [`Resource`] wraps `Send + Sync + 'static` state. Add
    //! [`macro@resource`] to the state type, then construct it with
    //! [`Resource::new`]. The attribute implements [`NifResource`].
    //! [`OnOwnerDown`] is the cleanup hook that fires when the owning process
    //! exits; it receives that process as a [`Pid`](crate::process::Pid). Native process and service contexts expose the
    //! [`ResourceOwner`] capability through their `resource_owner` method.
    //! [`ResourceError`] reports closed, poisoned, and mismatched handles.
    //!
    //! # Examples
    //!
    //! ```
    //! use std::sync::atomic::{AtomicU64, Ordering};
    //! use dreamvm::resources::{Resource, ResourceError, resource};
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
        ExitReasonView, NifResource, OnOwnerDown, OwnerDownCtx, Resource, ResourceError,
        ResourceOwner, ResourceOwnerError, ResourceState,
    };
    pub use dreamvm_nif_derive::{NativeResource as Resource, native_resource as resource};
}

pub mod dev {
    //! Hot-reload and zero-drop listener handoff helpers for interactive development.
    //!
    //! **Stability: experimental.** These helpers coordinate with `dreamvm dev`
    //! during local development and fall back to ordinary binding in standalone
    //! or release processes.
    //!
    //! When an outer Rust application uses [`take_or_bind_listener`] instead of
    //! `TcpListener::bind`, `dreamvm dev` keeps the listening socket open while
    //! recompiling the outer binary and transfers the descriptor to the next
    //! process generation without dropping waiting connections.
    //! [`VmConfig::enable_dev_reload`](crate::embed::VmConfig::enable_dev_reload)
    //! enables in-process generational reload hooks on an embedded [`Vm`](crate::embed::Vm).
    //! [`ResourceReloadAction`] and [`ServiceReloadAction`] classify how state
    //! layouts transition across reloaded generations.
    pub use dreamvm_host_runtime::dev::{
        ResourceReloadAction, ServiceReloadAction, take_or_bind_listener,
    };
}

pub mod introspection {
    //! Typed views of DREAM process and memory state, plus on-demand `Inspect` rendering.
    //!
    //! **Stability: experimental.** Field sets and names may still change.
    //!
    //! [`ProcessHandle::summary`](crate::process::ProcessHandle::summary)
    //! returns a [`ProcessSummary`] for one process, and
    //! [`Node::memory_stats`](crate::process::Node::memory_stats) returns VM
    //! [`MemoryStats`]. Both have explicit `_blocking` twins for synchronous
    //! hosts and report [`IntrospectionError`] once the VM has stopped.
    //!
    //! Derive [`macro@Inspect`] (`#[inspect(redact)]`, `#[inspect(skip)]`) on
    //! service or process state structs so `dreamvm_native:get_state/1,2` and
    //! crashdumps render live fields without runtime overhead on normal turns.
    pub use dreamvm_host_runtime::{IntrospectionError, MemoryStats, ProcessSummary};
    pub use dreamvm_nif::core_codec::{DynInspect, Inspect, render_inspect_to_detached_slab};
    pub use dreamvm_nif_derive::NativeInspect as Inspect;
}

/// Compiles the Rust snippets in the SDK reference pages and guides.
///
/// Each page becomes one item whose documentation is the page, so rustdoc runs
/// every `rust` block as a doctest. Filter one page with, for example,
/// `cargo test -p dreamvm --doc doc_pages::RefLifecycle`.
#[cfg(all(doctest, feature = "beam-core"))]
mod doc_pages {
    macro_rules! page {
        ($name:ident, $path:literal) => {
            #[doc = include_str!(concat!("../../../", $path))]
            pub struct $name;
        };
    }

    #[cfg(feature = "cluster")]
    page!(RefEmbedding, "docs/reference/rust-sdk/embedding.md");
    page!(RefDevReload, "docs/reference/rust-sdk/dev-reload.md");
    page!(
        RefEnvAndSuspend,
        "docs/reference/rust-sdk/env-and-suspend.md"
    );
    page!(RefImports, "docs/reference/rust-sdk/imports.md");
    page!(RefLifecycle, "docs/reference/rust-sdk/lifecycle.md");
    page!(RefMessaging, "docs/reference/rust-sdk/messaging.md");
    page!(
        RefNativeFunctions,
        "docs/reference/rust-sdk/native-functions.md"
    );
    page!(RefObservability, "docs/reference/rust-sdk/observability.md");
    page!(RefProcessHomes, "docs/reference/rust-sdk/process-homes.md");
    page!(
        RefTermsAndCodec,
        "docs/reference/rust-sdk/terms-and-codec.md"
    );
    page!(
        GuideCallingBeamFromRust,
        "docs/guides/calling-beam-from-rust.md"
    );
    page!(
        GuideCallingRustFromBeam,
        "docs/guides/calling-rust-from-beam.md"
    );
    page!(GuideComingFromRust, "docs/guides/coming-from-rust.md");
    page!(GuideCookbook, "docs/guides/cookbook.md");
    page!(
        GuideDevWorkflow,
        "docs/guides/dev-workflow-and-hot-reload.md"
    );
    #[cfg(feature = "cluster")]
    page!(
        GuideDistributedClusters,
        "docs/guides/distributed-clusters.md"
    );
    page!(GuideEmbedding, "docs/guides/embedding.md");
    page!(
        GuideErrorsAndLifecycle,
        "docs/guides/errors-and-lifecycle.md"
    );
    page!(GuideGettingStarted, "docs/guides/getting-started.md");
    page!(GuideImports, "docs/guides/imports.md");
    page!(GuideMessagesAndTerms, "docs/guides/messages-and-terms.md");
    page!(GuideMessaging, "docs/guides/messaging.md");
    page!(GuideObservability, "docs/guides/observability.md");
    page!(GuideOtpApplications, "docs/guides/otp-applications.md");
    page!(GuidePerformance, "docs/guides/performance.md");
    page!(GuideProcessHomes, "docs/guides/process-homes.md");
    page!(GuideSharedState, "docs/guides/shared-state.md");
    page!(GuideSupervision, "docs/guides/supervision.md");
    page!(GuideTroubleshooting, "docs/guides/troubleshooting.md");
}

/// The application prelude: `use dreamvm::prelude::*;`.
///
/// This is the small common path for defining typed protocols and services,
/// running receive-loop processes, and embedding a VM. More specialized APIs
/// remain available through [`embed`], [`process`], [`resources`], and the
/// other named modules.
///
/// Stability: each item keeps its home module's tier (`candidate` or
/// `experimental`); both may change before 1.0.
pub mod prelude {
    pub use crate::codec::{BeamCohortEncode, Bytes, Decode, DecodeFailure, Encode, OwnedTerm};
    pub use crate::embed::{
        AtomLimit, LimitError, ProcessLimit, ShutdownError, ShutdownOutcome, Vm, VmConfig,
    };
    pub use crate::introspection::{DynInspect, Inspect};
    pub use crate::messaging::{Delivery, DownObject, Request};
    pub use crate::process::{
        AsyncCall, AsyncHandleCall, Atom, BirthMonitorReceipt, CallbackCtx, CallbackError,
        CallbackResult, FiberExit, Fun, FunControl, HandleCall, NoMessage, Node, NodeName, Pid,
        ProcessHandle, ProcessSpec, SerializedServiceContext, ServiceContext, ServiceInitContext,
        ServiceSpec, TypedAction, TypedCallReply, TypedGenServer, async_calls, atom, calls, mfa,
    };
}
