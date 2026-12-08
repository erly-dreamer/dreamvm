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
//! Typed requests let Rust callers and BEAM code share the same protocol. The
//! reply type states every outcome, including a sum that does not fit in an
//! `i64`:
//!
//! ```
//! use dreamvm::prelude::*;
//!
//! #[derive(Encode, Decode, Request)]
//! #[term(tuple)]
//! #[reply(Result<i64, String>)]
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
//!     ) -> TypedCallReply<Result<i64, String>, Self> {
//!         TypedCallReply::Reply(
//!             request
//!                 .left
//!                 .checked_add(request.right)
//!                 .ok_or_else(|| "overflow".to_owned()),
//!         )
//!     }
//! }
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let vm = Vm::start_blocking(VmConfig::new())?;
//!     let calculator = vm
//!         .node()
//!         .spawn_service_blocking(ServiceSpec::typed(|| Calculator))?;
//!     let timeout = std::time::Duration::from_secs(2);
//!     assert_eq!(
//!         calculator.call_blocking(Add { left: 20, right: 22 }, timeout)?,
//!         Ok(42),
//!     );
//!     assert_eq!(
//!         calculator.call_blocking(Add { left: i64::MAX, right: 1 }, timeout)?,
//!         Err("overflow".to_owned()),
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
//! With the default `full` feature (`beam-core`, `cluster`, `tls`), the `bif`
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
//! [`Vm`](crate::embed::Vm) owns the runtime threads and graceful shutdown;
//! `vm.node()` returns a cheap, cloneable [`Node`](crate::process::Node) handle
//! for spawning and calling actors. [`Node`](crate::process::Node) and
//! [`ProcessHandle`](crate::process::ProcessHandle) are non-owning routes into
//! that VM: dropping either handle does not stop a process or keep the VM
//! alive.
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
//! # 3. Minimal embedded / sandboxed BEAM interpreter (ScriptSandbox and VmIsolate, synchronous on calling thread)
//! dreamvm = { version = "0.1", default-features = false, features = ["beam-core"] }
//!
//! # 4. Full OTP + Elixir + Cranelift JIT + mTLS + Rustler SDK (default)
//! dreamvm = "0.1"
//! ```
//!
//! Canonical identity types such as [`Port`](crate::process::Port) remain
//! available across all profiles for shared protocol types.
//! With defaults disabled and no features selected, the SDK still runs native
//! Rust processes. Enable `actors` to add Tokio or `beam-core` to run BEAM code.
//!
//! ## Guides
//!
//! - [Start from Rust](https://github.com/erly-dreamer/dreamvm/blob/main/docs/guides/start/02-start-from-rust.md)
//!   introduces services, process homes, ownership, and testing.
//! - [Embedding DREAM](https://github.com/erly-dreamer/dreamvm/blob/main/docs/reference/rust-sdk/embedding.md) covers runtime
//!   bundles, multiple VMs, and shutdown.
//! - [SDK surface inventory](https://github.com/erly-dreamer/dreamvm/blob/main/docs/reference/rust-sdk/surface-inventory.md)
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
#![cfg_attr(docsrs, feature(doc_cfg))]

extern crate self as dreamvm;

/// Implementation paths used by macros re-exported through this facade.
///
/// These paths are not part of the author API. Macros use them so generated
/// code needs only the SDK dependency.
#[doc(hidden)]
pub mod __private {
    pub mod core_bif {
        pub use dreamvm_core_bif::{
            BifDeclaration, BifErr, BifRet, BifVal, CoreBifEnv, CoreBifFn, CoreBifRegistration,
            PreparedReentrantBox, ReentrantBifEntry, ReentrantBifSchedule, ReentrantStartErr,
            ReentrantStartOutcome, RegionOwnerBifExt, dev_abi,
        };
    }
    pub use dreamvm_core_heap as core_heap;
    pub use dreamvm_core_word as core_word;
    pub use dreamvm_host_runtime as host_runtime;
    #[cfg(feature = "dev-reload")]
    pub use dreamvm_host_runtime::dev_reload;
    pub use dreamvm_host_runtime::{AsyncCallStep, CallCons, DispatchTypedCalls};
    pub use dreamvm_nif as nif;
    pub use dreamvm_nif::core_codec::{
        BifCtxSink, CachedAtomKey, FlatMapFieldCache, TurnByteScratch,
    };
    pub use dreamvm_resources as resources;
    pub use erly_symbols as symbols;
    pub use inventory;
    /// Runtime entry helpers for same-pid reentrant `#[bif]` expansions.
    #[cfg(feature = "beam-core")]
    #[doc(hidden)]
    pub mod reentrant {
        pub use dreamvm_core_bif::dev_abi::{
            self, DEV_ABI_CONSTANTS_WORD_COUNT, DEV_ABI_LAYOUT_WORD_COUNT, DEV_ABI_SCHEMA_VERSION,
            DevBinView, DevColdEntry, DevDropFn, DevHostOps, DevOwnedSlab, DevReentrantBifFactory,
            DevReentrantBifRegistration, DevResumeFn, DevResumeIn, DevResumeKind, DevSlabView,
            DevStartEnv, DevStartFn, DevStartOut, DevStaticStr, DevStatus, DevStepKind, DevStepOut,
            DevWaker, dev_abi_constants_words, dev_abi_layout_words,
        };
        pub use dreamvm_core_bif::{
            BifErr, BifRet, BifVal, CoreBifEnv, CoreBifRegistration, PreparedReentrantBox,
            ReentrantBifEntry, ReentrantBifSchedule, ReentrantStartErr, ReentrantStartFn,
        };
        pub use dreamvm_host_runtime::reentrant_bif::dev_leaf;
        pub use dreamvm_host_runtime::reentrant_bif::{
            AsyncBifStartArgs, BeamRaised, BifAsyncCtx, BifCallError, BifThreadCtx,
            PreparedReentrantTask, ReentrantLowerCallError, ReentrantLowerEncode,
            ReentrantLowerRaiseError, ThreadBifStartArgs, box_async_task, box_thread_task,
            decode_reentrant_arg_caught, drop_reentrant_arg_caught, panic_payload_to_outcome,
            unreachable_reentrant_bif_stub,
        };
        #[cfg(feature = "fiber")]
        pub use dreamvm_host_runtime::reentrant_bif::{
            BifFiberCtx, FiberBifStartArgs, box_fiber_task,
        };
        pub use dreamvm_nif::core_codec::{BeamDecode, BeamEncode};
        pub use dreamvm_nif::typed_bif::{
            TypedBifNodeCtx, TypedBifOut, TypedBifRaiseError, make_typed_bif_decoder,
        };
    }
    /// Traits for SDK crates that lend `#[import(process)]` calls a context
    /// wrapping [`BifAsyncCtx`](crate::bif::BifAsyncCtx).
    #[cfg(feature = "beam-core")]
    #[doc(hidden)]
    pub mod imports {
        pub use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
        pub use dreamvm_nif::imports::{
            AsyncProcessImportHost, BeamModuleImportDeclaration, ImportArgBuilder, ImportArgPack,
            ImportArgumentEncoder, ImportReply, PrepareProcessImportHost,
        };
    }
    #[cfg(feature = "tokio")]
    pub use tokio;
}

/// Register a typed Rust service that BEAM application code can start.
///
/// `type_name` is an exact atom name matched by
/// `dreamvm_native:spawn_link(Type, Arguments)` and
/// `dreamvm_native:spawn_link(Type, Arguments, Name)`. The constructor owns the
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
/// fn counter(init: Init) -> ServiceSpec {
///     let initial = init.initial;
///     ServiceSpec::typed(move || Counter(initial))
/// }
/// dreamvm::register_service!("counter", counter);
/// ```
#[cfg(feature = "beam-core")]
#[cfg_attr(docsrs, doc(cfg(feature = "beam-core")))]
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
///
/// Both module and function must be string literals. Use
/// [`Mfa::try_new`](crate::process::Mfa::try_new) for runtime strings.
#[macro_export]
macro_rules! mfa {
    ($module:expr, $function:expr, $arity:expr $(,)?) => {{
        let __arity: u32 = $arity;
        ::core::assert!(__arity <= 255, "BEAM MFA arity must be in 0..=255");
        $crate::__private::symbols::Mfa::new(
            $crate::__private::symbols::Atom::from_static($module),
            $crate::__private::symbols::Atom::from_static($function),
            __arity,
        )
    }};
}

/// Durable, location-transparent virtual actors ("grains").
///
/// Stability: experimental; may change before 1.0.
#[cfg(feature = "grains")]
#[cfg_attr(docsrs, doc(cfg(feature = "grains")))]
pub mod grain;

mod fixed_atom {
    /// Construct an atom whose name is fixed in the program.
    ///
    /// The static lifetime keeps runtime-selected names on the VM-scoped
    /// [`Node::intern_atom`](crate::process::Node::intern_atom) path.
    /// Because this is `const fn`, the 255-character check runs at compile
    /// time when used in a `const` or `static` context. Runtime calls
    /// still validate length.
    ///
    /// # Panics
    ///
    /// Panics when `name` contains more than 255 Unicode characters.
    pub const fn atom(name: &'static str) -> erly_symbols::Atom {
        erly_symbols::Atom::from_static(name)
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
    //! represents integers outside Rust's primitive ranges. With the `serde`
    //! feature, `Json<T>` carries any serde type as a binary of JSON text.
    //!
    //! [`Encode`] writes a value directly into a [`raw::TermSink`] and returns
    //! the root [`raw::RawWord`]. [`Decode`] reads a value from a
    //! [`raw::TurnDecoder`] borrowed for one decoding turn, so `&str` and
    //! `&[u8]` fields can borrow binary payloads without copying. Most protocol
    //! types should derive both traits; a manual implementation uses the sink
    //! and decoder types in [`raw`]. Failures are reported as [`EncodeError`]
    //! and [`DecodeError`].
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
    #[cfg(feature = "serde")]
    #[cfg_attr(docsrs, doc(cfg(feature = "serde")))]
    pub use dreamvm_nif::Json;
    pub use dreamvm_nif::core_codec::{
        BeamDecode as Decode, BeamEncode as Encode, CoreDecodeError as DecodeError,
        CoreEncodeError as EncodeError, DecodeFailure,
    };
    pub use dreamvm_nif::term_cursor::{
        AtomView, BytesView, TermCursor, TermKind, TermView, TupleView,
    };
    pub use dreamvm_nif::{
        BeamException, BigInt, BigIntView, ByteList, Bytes, EvalArgs, ExceptionClass, OwnedTerm,
    };
    pub use dreamvm_nif_derive::{NativeDecode as Decode, NativeEncode as Encode};

    pub mod raw {
        //! Low-level word and sink primitives for manual codecs.
        //!
        //! A manual [`Encode`](super::Encode) implementation must return words
        //! produced by its supplied [`TermSink`]. A [`RawWord`] alone carries
        //! no proof that an address belongs to that sink. Manual decoders
        //! must read words from the corresponding [`TurnDecoder`].
        //! Derives and public BIF builders preserve provenance by construction.
        //!
        //! **Stability: internal.**
        pub use dreamvm_core_word::{BrandWord, RawWord};
        pub use dreamvm_nif::core_codec::{EvalArgs, TermSink, TurnDecoder, encode_to_bif_ctx};
    }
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
#[cfg_attr(docsrs, doc(cfg(feature = "beam-core")))]
pub mod bif {
    //! Define Rust functions that BEAM code calls as native functions.
    //!
    //! **Stability: experimental.** [`macro@bif`] generates registration and
    //! the dispatch shim. The runtime owns reduction accounting and panic
    //! isolation.
    //!
    //! The `#[bif(module = "...")]` attribute infers the
    //! BEAM arity from the Rust parameters, decodes arguments via
    //! [`Decode`](crate::codec::Decode), and encodes return values via
    //! [`Encode`](crate::codec::Encode) (turning `Result<T, E>` into `{ok, T}`
    //! or `{error, E}`, or raising a BEAM error on `Result<T, BifErr>`):
    //!
    //! ```
    //! use dreamvm::bif::bif;
    //! use dreamvm::codec::Encode;
    //!
    //! #[derive(Encode)]
    //! pub enum DiscountError {
    //!     InvalidPercent,
    //! }
    //!
    //! #[bif(module = "native_example")]
    //! pub fn apply_discount(cents: u64, percent: u8) -> Result<u64, DiscountError> {
    //!     if percent > 100 {
    //!         return Err(DiscountError::InvalidPercent);
    //!     }
    //!     let discount = (u128::from(cents) * u128::from(percent) / 100) as u64;
    //!     Ok(cents - discount)
    //! }
    //! # assert!(matches!(apply_discount(u64::MAX, 100), Ok(0)));
    //! ```
    //!
    //! The function keeps its name and signature, so Rust code and plain unit
    //! tests call `apply_discount(1000, 10)` directly, without a VM.
    //!
    //! Add `raw, arity = N` to inspect arguments with [`BifEnv`] and [`BifVal`].
    //! Return a value or a [`BifFailure`] to raise a custom BEAM exception.
    //! Use `elixir = "MyApp.Native"` to register an Elixir alias.
    //! [`macro@bif_module`] supplies the module name for a group of declarations.
    //!
    //! ```
    //! use dreamvm::bif::{BifEnv, BifErr, BifTestHarness, BifVal, bif};
    //!
    //! #[bif(raw, module = "native_example", arity = 1)]
    //! fn sum_pair<'call>(env: &mut BifEnv<'_, 'call>, args: &[BifVal<'call>])
    //!     -> Result<BifVal<'call>, BifErr>
    //! {
    //!     let (a, b): (i64, i64) = env.decode(args[0]).map_err(|_| BifErr::BadArg)?;
    //!     let sum = a.checked_add(b).ok_or(BifErr::BadArith)?;
    //!     env.encode(&sum).map_err(|_| BifErr::SystemLimit)
    //! }
    //!
    //! let sum = BifTestHarness::run::<i64>(|env| {
    //!     let pair = env.encode(&(20_i64, 22_i64)).map_err(|_| BifErr::SystemLimit)?;
    //!     sum_pair(env, &[pair])
    //! });
    //! assert_eq!(sum, Ok(42));
    //! ```
    //!
    //! To branch on a term's type or read part of it without converting the
    //! whole, look at it with `env.view(args[0])`, which returns a [`TermView`].
    //! An [`AtomMapSchema`] speeds up reading and building maps that share one
    //! set of atom keys.
    //!
    //! When keeping an unchanged NIF wrapper module, pass the generated
    //! `*_BIF` constants to [`register_nif_interception`]. The declaration is
    //! checked as an exact function set when the VM starts, so a mistyped
    //! module or omitted native function fails before the wrapper is loaded.
    pub use dreamvm_bif_macro::{bif, bif_module};
    pub use dreamvm_core_bif::{
        AtomMapSchema, AtomView, BifErr, BifRet, BifVal, BytesView, FlatMapValues, IntView,
        ListIter, ListView, MapView, TermView, TupleView,
    };
    pub use dreamvm_core_code::register_nif_interception;
    #[cfg(feature = "fiber")]
    #[cfg_attr(docsrs, doc(cfg(feature = "fiber")))]
    pub use dreamvm_host_runtime::reentrant_bif::BifFiberCtx;
    pub use dreamvm_host_runtime::reentrant_bif::{
        BeamRaised, BifAsyncCtx, BifCallError, BifThreadCtx,
    };
    pub use dreamvm_nif::typed_bif::TypedBifRaiseError;
    pub use dreamvm_nif::{BifEnv, BifFailure, BifTestHarness, ExceptionClass};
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
    //! [`Vm`] owns the runtime threads and graceful shutdown; `vm.node()`
    //! returns a cheap, cloneable [`Node`](crate::process::Node) handle for
    //! spawning and calling actors. `Node` clones are non-owning: they remain
    //! valid values after shutdown, and operations that need the stopped VM
    //! return a typed `VmStopped` error.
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
    //! # Share Rust values inside one VM
    //!
    //! A VM's extensions are Rust values, at most one of each type, that its
    //! native functions and processes share. Use them instead of a `static` for
    //! a connection pool or a cache, so two VMs in one program stay separate:
    //!
    //! ```
    //! use std::sync::Arc;
    //!
    //! use dreamvm::prelude::*;
    //!
    //! struct Greeting(&'static str);
    //!
    //! let vm = Vm::start_blocking(VmConfig::new().with_extension_arc(Arc::new(Greeting("hi"))))?;
    //! let greeting = vm.node().extension::<Greeting>().expect("set above");
    //! assert_eq!(greeting.0, "hi");
    //! assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    //! # Ok::<(), Box<dyn std::error::Error>>(())
    //! ```
    pub use dreamvm_core_bif::ExtensionError;
    /// Why the `kernel` application's keys could not be loaded, from
    /// [`BeamBootError::as_kernel_application_source`].
    #[cfg(feature = "beam-core")]
    #[cfg_attr(docsrs, doc(cfg(feature = "beam-core")))]
    pub use dreamvm_core_code::AppKeysLoadError;
    pub use dreamvm_host_runtime::boot_error::{BootExecError, SchedulerRuntimeError};
    /// Where Mix builds a project, shared by
    /// [`VmConfig::from_project_with_mix_build`],
    /// [`VmConfig::from_project_dir_with_mix_build`], and the `toolchain`
    /// feature's Mix functions so a VM loads what Mix built.
    #[cfg(feature = "config")]
    #[cfg_attr(docsrs, doc(cfg(feature = "config")))]
    pub use dreamvm_host_runtime::config::MixBuild;
    #[cfg(feature = "beam-core")]
    #[cfg_attr(docsrs, doc(cfg(feature = "beam-core")))]
    pub use dreamvm_host_runtime::{
        ApplicationBundle, ApplicationBundleError, EmbeddedApplication, EmbeddedArchive,
        EmbeddedFileType, PrevalidatedBootImage, RuntimeArchiveError, RuntimeBundle,
        RuntimeBundleError, RuntimeProfile, SnapshotCaptureError, SnapshotDecodeError,
    };
    pub use dreamvm_host_runtime::{
        AtomLimit, BeamBootError, BeamBootStage, BeamEnvironment, BeamEnvironmentError, BootError,
        ChildCommandInstallError, ChildCommandPolicy, ChildCommandPolicyError, ConfigError,
        DEFAULT_SLICE_REDUCTIONS, ExtensionInitCtx, ExtensionInitError, IsolateMemorySnapshot,
        LimitError, MAX_SCHEDULERS, ProcessLimit, SchedulerTopology, SchedulerTopologyError,
        ShutdownError, ShutdownOutcome, SliceBudgetHandle, SlicePolicy, SlicePolicyError, Vm,
        VmConfig, VmRunError,
    };
}

/// Run untrusted or multi-tenant BEAM workloads inside capability-gated isolates and synchronous script sandboxes.
///
/// **Stability: experimental.** Capability policies, quota fields, and bridge types may
/// change before 1.0.
#[cfg(feature = "beam-core")]
#[cfg_attr(docsrs, doc(cfg(feature = "beam-core")))]
pub mod sandbox;

#[cfg(all(feature = "toolchain", unix))]
#[cfg_attr(docsrs, doc(cfg(all(feature = "toolchain", unix))))]
pub mod toolchain {
    //! Run the embedded Erlang and Elixir toolchain from an application executable.
    //!
    //! **Stability: experimental.** This API may change before 1.0.
    //!
    //! Mix, `peer`, and other BEAM tools start `mix`, `erl`, `elixir`, and
    //! their siblings as child processes. When an application embeds DREAM,
    //! [`ChildCommandPolicy::current_executable`](crate::embed::ChildCommandPolicy::current_executable)
    //! maps those names to the application's own executable, so `main` hands
    //! tool runs to [`dispatch`] first:
    //!
    //! ```no_run
    //! use std::process::ExitCode;
    //!
    //! fn main() -> ExitCode {
    //!     if let Some(exit) = dreamvm::toolchain::dispatch() {
    //!         return exit;
    //!     }
    //!     ExitCode::SUCCESS
    //! }
    //! ```
    //!
    //! [`compile_mix_project`] runs `mix compile` in a Mix project using this
    //! executable. Pass the same [`MixBuild`](crate::embed::MixBuild) to
    //! [`VmConfig::from_project_dir_with_mix_build`](crate::embed::VmConfig::from_project_dir_with_mix_build)
    //! so the VM loads what was built:
    //!
    //! ```no_run
    //! use std::path::Path;
    //!
    //! use dreamvm::embed::MixBuild;
    //! use dreamvm::toolchain::{MixOutput, compile_mix_project};
    //!
    //! fn build_beam() -> Result<(), dreamvm::toolchain::MixError> {
    //!     let build = MixBuild::new("dev");
    //!     compile_mix_project(Path::new("beam"), &build, MixOutput::Inherit)
    //! }
    //! ```
    //!
    //! [`mix`] returns a `Command` for any other Mix task (such as `deps.get`).
    //! Enable `embedded-elixir` as well for an executable that carries its own
    //! Erlang/OTP and Elixir and needs neither installed.
    pub use dreamvm_runner::toolchain::{MixError, MixOutput, compile_mix_project, dispatch, mix};
}

#[cfg(feature = "cluster")]
#[cfg_attr(docsrs, doc(cfg(feature = "cluster")))]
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
    //! `net_ticktime`, TLS through `NodeTlsConfig` (`tls`), multi-stream QUIC
    //! through `NodeQuicConfig` (`quic`), and per-peer cookies.
    //! [`VmNodeExt::named_node_epmd`] reports the EPMD address a running VM
    //! registered with and its [`EpmdOwnership`]. [`NamedVm::stop`] and
    //! [`VmCluster::stop`] close the listener and peer connections and release
    //! the name before the VM drains. [`VmCluster::partition`] and
    //! [`VmCluster::heal`] stop and restore message delivery between groups
    //! of members, so a test or demo can watch the application ride out
    //! peers that stop answering.
    //!
    //! A start failure is a [`NamedNodeError`] carrying the VM's
    //! [`BootError`](crate::embed::BootError), an [`EpmdStartError`], a
    //! [`DistNodeError`] from the configuration, listener, or EPMD
    //! registration (setting both `tls` and `quic` is a configuration error),
    //! or the [`SpawnError`](crate::process::SpawnError) of the service
    //! answering `dreamvm_cluster:members/0`. A cluster failure is a
    //! [`VmClusterError`] naming the member that did not start, the pair whose
    //! dial failed (with the underlying dial error as its source), or the member
    //! whose view of the cluster did not converge before the mesh deadline.
    pub use dreamvm_cluster::{DistNodeError, EpmdOwnership, EpmdStartError, EpmdStrategy};
    #[cfg(feature = "quic")]
    #[cfg_attr(docsrs, doc(cfg(feature = "quic")))]
    pub use dreamvm_cluster::{NodeQuicConfig, QuicDistStats, QuicTransportTuning};
    #[cfg(feature = "tls")]
    #[cfg_attr(docsrs, doc(cfg(feature = "tls")))]
    pub use dreamvm_cluster::{NodeTlsConfig, TlsVerifyMode};
    pub use dreamvm_host_runtime::embedded_node::{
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
    //! [`Vm`](crate::embed::Vm) owns the runtime threads and graceful shutdown;
    //! `vm.node()` returns a cheap, cloneable [`Node`] handle for spawning and
    //! calling actors. [`Node`] spawn methods return a [`ProcessHandle`]. Call,
    //! cast, or send through the handle directly, or give the `Node` that
    //! created it any [`IntoNodeDest`] destination: a handle, a registered name
    //! as an [`Atom`] or `&str`, an `(Atom, NodeName)` pair, or a [`NodeDest`]
    //! for OTP's `{global, Name}` and `{via, Module, Name}` forms. A `global`
    //! or `via` name resolves through `Module:whereis_name/1` on each use; a
    //! send waits at most [`RESOLVE_TIMEOUT`] for that lookup.
    //!
    //! Errors follow what Erlang code observes. A send to a dead pid succeeds
    //! and a send to an unregistered name fails, so send and cast report
    //! [`SendError`]. A call reports [`CallError`], including the server's exit
    //! reason when it goes down first. Every call takes an explicit
    //! [`Duration`](std::time::Duration) timeout. [`Node::multi_call`] calls
    //! several [`NodeDest`] destinations under one deadline and returns a
    //! [`MultiCallOutcome`] for each. [`ProcessHandle::wait`] returns the exit
    //! reason as an [`OwnedTerm`](crate::codec::OwnedTerm) or a [`WaitError`].
    //! A handle from another VM is rejected with [`NodeDestError`] rather than
    //! routed by its pid number, as is a `&str` name longer than an atom allows.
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
    //! `sleep`, link, monitor, and timer operations. Every process body returns
    //! `Result<(), `[`ProcessExit`]`>` to exit `normal` on `Ok(())` or with an
    //! explicit reason atom on `Err`. [`Node::with_process`] runs an async body
    //! on the caller's own task as a real process with an [`AsyncCtx`]; the
    //! body may borrow locals and hold non-`Send` values, and
    //! [`ProcessScopeError`] reports why it returned no value.
    //!
    //! ## Supervision
    //!
    //! Build a [`SupervisorSpec`] and start it with [`Node::spawn_supervisor`]
    //! (or [`Node::spawn_supervisor_linked`] to attach it under an existing
    //! BEAM or native parent process). The returned [`SupervisorHandle`] can
    //! start, terminate, restart, and delete children while the tree is
    //! running, and OTP's `supervisor:which_children/1` and
    //! `supervisor:count_children/1` inspect native supervisors directly.
    //! [`Child::service`] accepts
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
    //! A service in DREAM is a stateful Rust [`TypedGenServer`] or
    //! [`raw::GenServer`] process. Implement [`TypedGenServer`], construct a
    //! [`ServiceSpec::typed`] factory, and pass it to [`Node::spawn_service`]:
    //! the callbacks speak the [`codec`](crate::codec), not raw terms. List
    //! request types with [`calls!`](calls), then implement
    //! [`HandleCall<R>`](HandleCall) for each one; its
    //! [`Request`](crate::messaging::Request) determines the [`TypedCallReply`]
    //! type. Casts reach `handle_cast` and plain messages reach `handle_info`.
    //! [`NoMessage`] marks an unsupported channel. A preconstructed value
    //! starts once directly through [`Node::spawn_service_once`] (or under a
    //! registered atom name via [`Node::spawn_service_once_with`]).
    //! [`TypedHibernate`] with [`HibernateAfter`] (via
    //! [`ServiceSpec::builder`] or
    //! [`Node::spawn_hibernating_service_once`]) lets an idle service keep a
    //! smaller dormant state.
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
    pub use crate::fixed_atom::atom;
    pub use crate::mfa;
    #[cfg(feature = "beam-core")]
    #[cfg_attr(docsrs, doc(cfg(feature = "beam-core")))]
    pub use crate::register_service;
    #[cfg(feature = "fiber")]
    #[cfg_attr(docsrs, doc(cfg(feature = "fiber")))]
    pub use dreamvm_host_runtime::Fiber;
    #[cfg(feature = "tokio")]
    #[cfg_attr(docsrs, doc(cfg(feature = "tokio")))]
    pub use dreamvm_host_runtime::SignalStream;
    pub use dreamvm_host_runtime::{
        AsyncCall, AsyncCtx, AsyncHandleCall, AtomInternError, AutoShutdown, BirthMonitorReceipt,
        BoundedEvalError, CallError, CallbackCtx, CallbackError, CallbackResult, CallbackScope,
        Child, ChildType, CompileError, CompileStage, DEFAULT_STACK_BYTES, DeferredCallReply,
        EntryBudget, EvalArgs, EvalError, FiberApplyError, FiberCallError, FiberSendError, Fun,
        FunArgs, FunControl, HandleCall, HibernateAfter, InitExpired, IntoAtomName,
        IntoCallbackReturn, IntoNodeDest, IntoServiceInit, IntoStopReason, Modules,
        MultiCallOutcome, NoMessage, Node, NodeDest, NodeDestError, OnceServiceOptions,
        PidScopeError, ProcessDest, ProcessEffectError, ProcessExit, ProcessHandle, ProcessHome,
        ProcessMonitor, ProcessScopeError, ProcessSpec, RESOLVE_TIMEOUT, RawServiceBuilder,
        RecvTimeout, ReferenceMintError, RegisteredNameOwner, ResolveError, RestartType, SendError,
        SerializedServiceContext, ServiceBuilder, ServiceContext, ServiceInitContext, ServiceSpec,
        Shutdown, SpawnError, SpecError, SupervisorChild, SupervisorChildCounts,
        SupervisorChildStartError, SupervisorChildStatus, SupervisorHandle,
        SupervisorOperationError, SupervisorSpec, SupervisorStrategy, ThreadCtx, TryRecvError,
        TypedAction, TypedCallReply, TypedGenServer, TypedHibernate, TypedImport, WaitError,
        async_calls, calls,
    };
    pub use dreamvm_host_runtime::{OsSignal, SignalTrap, TrapSignalError};
    pub use erly_symbols::{Atom, AtomError, Mfa, MfaParseError, NodeName, Pid, Port, Ref};

    /// A reusable specification for a process hosted on a Tokio task.
    pub type AsyncProcessSpec = ProcessSpec<dreamvm_host_runtime::home::AsyncTask>;

    /// A reusable specification for a process hosted on a bounded OS thread.
    pub type ThreadProcessSpec = ProcessSpec<dreamvm_host_runtime::home::Thread>;

    /// A reusable specification for a process hosted on a VM-owned fiber stack.
    #[cfg(feature = "fiber")]
    #[cfg_attr(docsrs, doc(cfg(feature = "fiber")))]
    pub type FiberProcessSpec = ProcessSpec<dreamvm_host_runtime::home::Fiber>;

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
        //! [`ServiceSpec::gen_server_builder`](super::ServiceSpec::gen_server_builder)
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
}

pub mod imports {
    //! Call BEAM modules from Rust through typed imports.
    //!
    //! **Stability: experimental.**
    //!
    //! [`macro@beam_module`] turns body-less Rust signatures into typed calls to
    //! a BEAM module. Pass the module atom as a string, or use
    //! `elixir = "MyApp.Native"` for an Elixir alias.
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
    //! Dropping the async wrapper cancels its helper and discards a late reply.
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
        ImportResultPolicy, registered_beam_module_imports,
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
        ResourceReloadAction, ServiceReloadAction, mark_ready, take_or_bind_listener,
    };
    pub use dreamvm_nif_derive::NativeService as ReloadableService;
}

pub mod time {
    //! The VM clocks, and deadline scaling for debug builds and busy hosts.
    //!
    //! **Stability: experimental.**
    //!
    //! [`monotonic_ns`], [`elapsed_monotonic_ns`] and [`system_time_ns`] read the same
    //! clocks as Erlang's `erlang:monotonic_time/1` and `erlang:system_time/1`. Inside a
    //! simulation or a sandbox, that is the simulated or coarsened clock:
    //!
    //! ```
    //! let started = dreamvm::time::monotonic_ns();
    //! let elapsed = dreamvm::time::monotonic_ns() - started;
    //! assert!(elapsed >= 0);
    //! ```
    pub use dreamvm_host_runtime::time::{
        DEFAULT_DEBUG_TIMEOUT_SCALE, elapsed_monotonic_ns, monotonic_ns, scaled_deadline,
        system_time_ns,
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
    pub use dreamvm_nif::core_codec::{DynInspect, Inspect};
    pub use dreamvm_nif_derive::NativeInspect as Inspect;
}

/// Compiles the Rust snippets in the project README, SDK reference, and guides.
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

    #[cfg(all(feature = "actors", feature = "grains", feature = "cluster"))]
    page!(PageFeatures, "docs/features.md");
    #[cfg(feature = "cluster")]
    page!(RefEmbedding, "docs/reference/rust-sdk/embedding.md");
    page!(RefDevReload, "docs/reference/rust-sdk/dev-reload.md");
    #[cfg(feature = "grains")]
    page!(RefGrains, "docs/reference/rust-sdk/grains.md");
    page!(RefImports, "docs/reference/rust-sdk/imports.md");
    page!(RefLifecycle, "docs/reference/rust-sdk/lifecycle.md");
    page!(RefMessaging, "docs/reference/rust-sdk/messaging.md");
    page!(
        RefNativeFunctions,
        "docs/reference/rust-sdk/native-functions.md"
    );
    page!(RefObservability, "docs/reference/rust-sdk/observability.md");
    page!(RefProcessHomes, "docs/reference/rust-sdk/process-homes.md");
    page!(RefSandbox, "docs/reference/rust-sdk/sandbox.md");
    page!(
        RefTermsAndCodec,
        "docs/reference/rust-sdk/terms-and-codec.md"
    );
    #[cfg(feature = "full")]
    mod guides {
        page!(Readme, "README.md");
        page!(GuideInstall, "docs/guides/start/01-install.md");
        page!(
            GuideStartFromRust,
            "docs/guides/start/02-start-from-rust.md"
        );
        page!(
            GuideStartFromBeam,
            "docs/guides/start/03-start-from-beam.md"
        );
        page!(
            GuideTroubleshooting,
            "docs/guides/start/04-troubleshooting.md"
        );

        page!(
            GuideWhyProcessesAndFirstActor,
            "docs/guides/actors/01-why-processes-and-first-actor.md"
        );
        page!(
            GuideMessagesTermsAndCodecs,
            "docs/guides/actors/02-messages-terms-and-codecs.md"
        );
        page!(
            GuideSupervisionAndFailure,
            "docs/guides/actors/03-supervision-and-failure.md"
        );
        page!(GuideProcessHomes, "docs/guides/actors/04-process-homes.md");
        page!(GuideSharedState, "docs/guides/actors/05-shared-state.md");

        page!(
            GuideRustBifsForBeam,
            "docs/guides/polyglot/01-rust-bifs-for-beam.md"
        );
        page!(
            GuideReentrantBifsAndClosures,
            "docs/guides/polyglot/02-reentrant-bifs-and-closures.md"
        );
        page!(
            GuideCallingBeamFromRust,
            "docs/guides/polyglot/03-calling-beam-from-rust.md"
        );
        page!(
            GuideElixirWithRust,
            "docs/guides/polyglot/04-elixir-with-rust.md"
        );
        page!(
            GuideErlangAndGleamWithRust,
            "docs/guides/polyglot/05-erlang-and-gleam-with-rust.md"
        );
        page!(
            GuideDevReloadLintsAndSpecs,
            "docs/guides/polyglot/06-dev-reload-lints-and-specs.md"
        );
        page!(
            GuideMigratingRustlerNifs,
            "docs/guides/polyglot/07-migrating-rustler-nifs.md"
        );

        page!(
            GuideWhatIsAGrain,
            "docs/guides/grains/01-what-is-a-grain.md"
        );
        page!(
            GuidePersistenceAndBackends,
            "docs/guides/grains/02-persistence-and-backends.md"
        );
        page!(
            GuidePassivationEffectsAndReminders,
            "docs/guides/grains/03-passivation-effects-and-reminders.md"
        );
        page!(
            GuideSchemaEvolution,
            "docs/guides/grains/04-schema-evolution.md"
        );
        page!(
            GuideElixirAndErlangGrains,
            "docs/guides/grains/05-elixir-and-erlang-grains.md"
        );

        page!(
            GuideConnectingNodes,
            "docs/guides/distribution/01-connecting-nodes.md"
        );
        page!(
            GuideTlsQuicAndTopologies,
            "docs/guides/distribution/02-tls-quic-and-topologies.md"
        );
        page!(
            GuideClusteredGrainsAndMigration,
            "docs/guides/distribution/03-clustered-grains-and-migration.md"
        );

        page!(
            GuideTestingRustAndBeam,
            "docs/guides/testing-and-sim/01-testing-rust-and-beam.md"
        );
        page!(
            GuideDeterministicSimulation,
            "docs/guides/testing-and-sim/02-deterministic-simulation.md"
        );
        page!(
            GuideChaosAndShrinking,
            "docs/guides/testing-and-sim/03-chaos-and-shrinking.md"
        );

        page!(
            GuideMetricsLoggingAndTop,
            "docs/guides/observability-and-debugging/01-metrics-logging-and-top.md"
        );
        page!(
            GuideProfilingAndTuning,
            "docs/guides/observability-and-debugging/02-profiling-and-tuning.md"
        );
        page!(
            GuideTimeTravelAndForensics,
            "docs/guides/observability-and-debugging/03-time-travel-and-forensics.md"
        );

        page!(
            GuideSingleBinaryAndSnapshots,
            "docs/guides/build-and-ops/01-single-binary-and-snapshots.md"
        );
        page!(
            GuideCodegenShakingAndCrossBuilds,
            "docs/guides/build-and-ops/02-codegen-shaking-and-cross-builds.md"
        );
        page!(
            GuideProductionDaemonsAndReleases,
            "docs/guides/build-and-ops/03-production-daemons-and-releases.md"
        );

        page!(GuideSandboxing, "docs/guides/sandboxing.md");

        page!(
            GuideAxumTokioEmbedding,
            "docs/guides/cookbook/axum-tokio-embedding.md"
        );
        page!(
            GuideBackpressureAndBoundedWork,
            "docs/guides/cookbook/backpressure-and-bounded-work.md"
        );
        page!(
            GuideCiDifferentialTesting,
            "docs/guides/cookbook/ci-differential-testing.md"
        );
        page!(
            GuideCustomGrainStorage,
            "docs/guides/cookbook/custom-grain-storage.md"
        );
    }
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
    pub use crate::codec::{Bytes, Decode, DecodeError, Encode, EncodeError, OwnedTerm};
    pub use crate::embed::{ShutdownError, ShutdownOutcome, Vm, VmConfig};
    pub use crate::introspection::Inspect;
    pub use crate::messaging::{Delivery, DownObject, ReplyTo, Request};
    pub use crate::process::{
        AsyncCall, AsyncCtx, AsyncHandleCall, Atom, CallError, CallbackError, CallbackResult,
        Child, EvalError, Fun, HandleCall, NoMessage, Node, NodeDest, NodeName, Pid, ProcessDest,
        ProcessEffectError, ProcessExit, ProcessHandle, ProcessMonitor, ProcessSpec, RecvTimeout,
        RestartType, SendError, SerializedServiceContext, ServiceContext, ServiceInitContext,
        ServiceSpec, Shutdown, SpawnError, SupervisorHandle, SupervisorSpec, SupervisorStrategy,
        ThreadCtx, TryRecvError, TypedAction, TypedCallReply, TypedGenServer, async_calls, atom,
        calls, mfa,
    };
}
