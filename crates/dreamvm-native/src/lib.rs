//! The public Rust SDK for running Rust code as part of a DREAM node.
//!
//! Add this crate as the only runtime dependency for native services. It
//! re-exports the codec, messaging, process, embedding, import, configuration,
//! resource, and introspection APIs through [`prelude`].
//!
//! ```
//! use dreamvm_native::prelude::*;
//!
//! #[derive(Clone, Encode, Decode, Request)]
//! #[term(tuple)]
//! #[reply(i64)]
//! struct Add {
//!     left: i64,
//!     right: i64,
//! }
//! ```
//!
//! The derived [`Request`](crate::messaging::Request) defines the request term
//! and its reply type once. The same protocol can be used by a Rust
//! [`Node`](crate::process::Node), a native service, or an Erlang/Elixir caller.
//!
//! ## Choose an API
//!
//! - [`codec`] converts Rust values to and from BEAM terms. Use
//!   [`Bytes`](crate::codec::Bytes) for binaries; `Vec<u8>` encodes as a BEAM
//!   list.
//! - [`messaging`] provides typed requests, destinations, deliveries, and reply
//!   capabilities.
//! - [`bif`] defines native functions behind BEAM module APIs, including
//!   environment-aware and dirty work.
//! - [`process`] provides typed services, supervision, and async,
//!   scheduler-fiber, and bounded OS-thread process homes. Runtime-host
//!   integration is under [`host`].
//! - [`embed`] runs DREAM inside a Rust program.
//! - [`imports`] calls BEAM functions through typed Rust declarations.
//! - [`interception`] keeps an existing NIF wrapper when its Rust functions are
//!   linked into the DREAM binary.
//! - [`config`] reads BEAM application environment values.
//! - [`resources`] stores shared Rust state behind BEAM resource handles.
//! - [`introspection`] reads process, memory, and ETS information.
//! - [`mod@env`] is the capability-bearing call context used by in-VM native
//!   code.
//!
//! Use [`process::TypedGenServer`] for request/reply services. Use
//! [`process::ProcessSpec`] when the work is better expressed as a receive loop,
//! async task, or blocking thread. The process module documents the tradeoffs.
//!
//! ## Testing
//!
//! [`dreamvm-test`] is the companion development dependency for VM
//! tests, real `.beam` fixtures, and differential oracles.
//!
//! ## Stability
//!
//! DREAM is pre-1.0. Module pages label API groups as `candidate` or
//! `experimental`; both may still change before 1.0. The generated SDK surface
//! inventory and the external-consumer workspace are checked by `just gate`.
//!
//! [`dreamvm-test`]: https://docs.rs/dreamvm-test

#![forbid(unsafe_code)]

extern crate self as dreamvm_native;

/// Implementation paths used by macros re-exported through this facade.
///
/// These are deliberately not part of the author API. Keeping them here lets
/// generated code honor the SDK's one-dependency contract.
#[doc(hidden)]
pub mod __private {
    pub use dreamvm_bif_traits as bif_traits;
    pub use dreamvm_error as error;
    pub use dreamvm_messaging as messaging;
    pub use dreamvm_nif as nif;
    pub use dreamvm_nif::__private::resources;
    pub use dreamvm_process as process;
    pub use dreamvm_term as term;
    pub use erly_symbols as symbols;
    pub use inventory;
    pub use tokio;
}

pub use dreamvm_code_server::register_nif_interception;

pub mod interception {
    //! Link an unchanged NIF wrapper to native Rust implementations.
    //!
    //! **Stability: experimental.** Declare package metadata with
    //! [`register_nif_interception`]. The native functions themselves use the
    //! ordinary DREAM registration surface.
    pub use crate::register_nif_interception;
}

pub mod codec {
    //! Terms and the typed codec (from `dreamvm-nif`).
    //!
    //! **Stability: candidate.** The B1/B2 conversion substrate; shape is
    //! settled.
    //!
    //! `#[derive(Encode, Decode)]` turns your Rust types into BEAM terms and
    //! back. The one line to internalise: `Vec<u8>` is a LIST, not a binary --
    //! reach for [`Bytes`] for byte buffers ([`IoData`] flattens iodata on
    //! decode). [`TermRef`] is the borrowed view a [`DecodeRef`] reads without
    //! copying. [`OwnedTerm`] carries an arbitrary detached term across threads
    //! or suspension. [`BigInt`] carries arbitrary-precision integers;
    //! [`ConvError`] is the decode-failure reason.
    //!
    //! [`TermBuilder`] is the opaque sink passed to a hand-written [`Encode`]
    //! implementation. Most protocol types should derive `Encode`; transparent
    //! wrappers can implement it by delegating to their inner value.
    //!
    //! [`Inspect`] (`#[derive(Inspect)]`) is the observability sibling: it
    //! renders a process's state as a map for `dreamvm_native:get_state/1` / the
    //! crash dump, with `#[inspect(redact)]` fields hidden behind `'$redacted'`.
    pub use dreamvm_nif::traits::{Decode, DecodeRef, Encode, Inspect};
    pub use dreamvm_nif::{
        BeamException, BigInt, Bytes, ConvError, ExceptionClass, IoData, OwnedTerm, TermBuilder,
        TermRef,
    };
    pub use dreamvm_nif_derive::{
        NativeDecode as Decode, NativeDecodeRef as DecodeRef, NativeEncode as Encode,
        NativeInspect as Inspect,
    };
}

pub mod messaging {
    //! The typed mailbox vocabulary (from `dreamvm-messaging`).
    //!
    //! **Stability: experimental.** This vocabulary may change before 1.0.
    //!
    //! [`Delivery`] is the OTP envelope unwrapped exactly once -- one match
    //! for calls, casts, and (later) signals and cluster events; [`classify`]
    //! is that unwrap. [`Request`] (with the `#[reply(T)]` derive) defines a
    //! call shape once; [`ReplyTo`] is the reply capability as data. [`Dest`]
    //! / [`IntoDest`] are the in-VM OTP destination grammar; [`DestError`] /
    //! [`ReplyError`] are what you match on when they fail. Off-VM
    //! [`Node`](crate::process::Node) operations use VM-scoped
    //! [`NodeDest`](crate::process::NodeDest) instead.
    pub use dreamvm_messaging::traits::Request;
    pub use dreamvm_messaging::{
        Delivery, Dest, DestError, IntoDest, OffHeapTerm, ReplyError, ReplyTo, classify,
    };
    pub use dreamvm_nif_derive::NativeRequest as Request;
}

pub mod env {
    //! Candidate types for the native BIF call context.
    //!
    //! **Stability: candidate.** [`NoSuspend`] is the concrete BIF capability
    //! state. [`CanSuspend`] reserves a future environment shape, but no public
    //! activation constructs it and fibers use their own scheduler protocol.
    //!
    pub use dreamvm_bif_traits::pole::{CanSuspend, IsSuspendable, NoSuspend, Pole};
    pub use dreamvm_bif_traits::{BifEnv, Env, EnvOps};
}

pub mod bif {
    //! Define native functions served through an existing BEAM module.
    //!
    //! **Stability: experimental.** [`macro@bif`] generates registration,
    //! reduction accounting, panic isolation, and the runtime dispatch shim.
    //! Add [`register_nif_interception`](crate::register_nif_interception) when
    //! keeping an unchanged NIF wrapper module.
    //!
    //! A regular BIF receives [`Term`] values. Set `wants_env = true` and take
    //! `&mut dyn `[`EnvOps`] as the first argument when the body needs
    //! non-suspending VM effects such as send, monitor, or timers. Long blocking
    //! work uses `schedule = "dirty_cpu"` or `"dirty_io"` and takes owned codec
    //! arguments plus a trailing [`CancelToken`].
    //!
    //! ```
    //! use dreamvm_native::prelude::*;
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
    //!         Term::atom(Atom::known("cancelled"))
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
    //! isolation, and link-time registration. Dirty functions additionally
    //! decode owned arguments before handing the body to the blocking pool.
    //!
    //! ## Cancellation
    //!
    //! Dirty work is cooperative. Poll [`CancelToken::is_cancelled`] at bounded
    //! intervals. Dropping or killing the waiting BEAM process flips the token;
    //! it cannot forcibly stop arbitrary Rust code.
    pub use dreamvm_bif_macro::bif;
    pub use dreamvm_bif_traits::EnvOps;
    pub use dreamvm_error::{Exception, NativeOutcome};
    pub use dreamvm_resources::cancel::CancelToken;
    pub use dreamvm_term::{ReprView, Term};
}

pub mod embed {
    //! Run one or more local DREAM VMs inside a Rust application.
    //!
    //! **Stability: experimental.** This API may change before 1.0.
    //!
    //! [`Dream::start`] boots a VM from [`DreamConfig::new`], with
    //! builders for runtime ownership, [`BeamEnvironment`], process limits, and
    //! shutdown. [`Dream::node`] returns its typed
    //! [`Node`](crate::process::Node) handle, and
    //! [`Dream::stop`] runs the bounded application drain and reports a
    //! [`ShutdownOutcome`]. Concurrent instances remain local and
    //! non-distributed; stopping one does not stop its siblings.
    pub use dreamvm_host_runtime::{
        ApplicationBundle, ApplicationBundleError, BeamEnvironment, BeamEnvironmentError,
        BootError, Dream, DreamConfig, EmbeddedApplication, RuntimeArchiveError, RuntimeBundle,
        RuntimeBundleError, RuntimeProfile, ShutdownOutcome,
    };
}

pub mod process {
    //! Typed services and native process homes.
    //!
    //! **Stability: experimental.** Typed services plus the async, thread, and
    //! fiber process tiers are available and still evolving. Scheduler-level
    //! host integration lives in [`crate::host`].
    //!
    //! [`Node`] spawn methods return a VM-scoped [`ProcessHandle`]. Call or send
    //! through the handle directly, or pass it as a [`NodeDest`] to the `Node`
    //! that created it. Independent local VMs can mint equal canonical [`Pid`]
    //! values, so `Node` deliberately does not accept a raw pid as a
    //! destination. [`Node::bind_pid`] is the explicit bridge when a canonical
    //! pid arrived through another trusted channel. `ProcessHandle::pid` and
    //! its [`Encode`](crate::codec::Encode) implementation expose the ordinary
    //! BEAM identity for protocols and diagnostics.
    //!
    //! ## The bare process tiers (async + thread + fiber)
    //!
    //! For a native process that is NOT gen_server-shaped -- an I/O fan-out loop,
    //! a blocking-C-library driver, a latency-coupled receive loop -- reach for
    //! [`ProcessSpec`]. `async_task` is a Home 3 Tokio task, `thread` a Home 4
    //! bounded-pool OS thread, and `fiber` a Home 2 VM-owned coroutine stack
    //! running in the scheduler; each IS a pid with the full mailbox, links,
    //! monitors, and supervision. The async/thread body waits on its mailbox
    //! ([`AsyncCtx`] / [`ThreadCtx`]: `recv` into a
    //! [`Delivery`](crate::messaging::Delivery), the thread tier adding
    //! [`recv_timeout`](ThreadCtx::recv_timeout) / [`RecvTimeout`]); the fiber
    //! body's ONE argument is [`Fiber`], with straight-line receive verbs
    //! (`fib.recv()` / [`recv_for`](Fiber::recv_for) with a [`Deadline`] /
    //! `recv_refs` / `sleep`) instead of a callback state machine. All answer a
    //! `Delivery::Call` without an `Env` via
    //! [`reply_via`](crate::messaging::ReplyTo::reply_via) and a captured
    //! [`Node`]. A fiber has scheduler-resolved effect methods, but no `Env` or
    //! direct reply method today. The body
    //! returns `Result<(), `[`ExitReason`]`>` -- the closure's return IS the exit
    //! reason ([`ExitReasonExt`] adds `shutdown`/`stop`). Every typed spec is
    //! passed to [`Node::spawn_process`], which reports a [`SpawnProcessError`]
    //! on init failure, timeout, or a saturated thread pool.
    //!
    //! ## Supervision
    //!
    //! Build a [`SupervisorSpec`] and start it with
    //! [`Node::spawn_supervisor`]. [`Child::process`] accepts a factory that
    //! returns a fresh `ProcessSpec` for every restart; this is required because
    //! each spec owns an `FnOnce` body. Restart strategy, restart type, shutdown
    //! policy, intensity, and nested supervisors use the ordinary OTP
    //! supervisor vocabulary. No OTP code path is required for a Rust-only
    //! tree.
    //!
    //! ## Typed callbacks (reach for these first)
    //!
    //! Implement [`TypedGenServer`], construct the service as an ordinary Rust
    //! value, and pass it to [`Node::spawn_typed_gen_server`]: the
    //! callbacks speak the [`codec`](crate::codec), not raw terms. List request
    //! types with [`calls!`](calls), then implement [`HandleCall<R>`](HandleCall)
    //! for each one; its [`Request`](crate::messaging::Request) determines the
    //! [`TypedCallReply`] type. `handle_cast` / `handle_info` receive decoded
    //! protocol values. The service owns its state, so callbacks update it through
    //! `&mut self` and return only a [`TypedCallReply`] or [`TypedAction`]. The
    //! required [`handle_foreign`](TypedGenServer::handle_foreign) callback sets
    //! the policy for messages outside the declared protocols. The same request
    //! definitions serve Elixir callers, native `Node::call`, and the service
    //! itself.
    //!
    //! [`Atom`], [`NodeName`], [`Pid`], [`Port`], and [`Ref`] are the identity
    //! types the host API speaks.
    pub use dreamvm_host_runtime::{
        AsyncCtx, AutoShutdown, CallError, Child, ChildType, EvalDispatchError, EvalError,
        ExitReason, ExitReasonExt, HandleCall, IntoNodeDest, Modules, NativeFiber, NoMessage, Node,
        NodeDest, NodeDestError, ProcessHandle, ProcessSpec, RecvTimeout, ResolveError,
        RestartStrategy, RestartType, SendError, Shutdown, SpawnError, SpawnProcessError,
        SpecError, SupervisorSpec, ThreadCtx, TypedAction, TypedCallReply, TypedGenServer, calls,
    };
    pub use dreamvm_host_runtime::{register_native_fiber, register_native_typed_gen_server};
    // The fiber (`sync`) tier's body handle + verbs (v0.8 D3). The fiber's own
    // receive-timeout is re-exported as `FiberRecvTimeout` to disambiguate from
    // the thread tier's channel-backed `RecvTimeout` (which also carries
    // `Closed` -- a fiber's mailbox never closes, so its timeout is unit).
    pub use dreamvm_fiber::{
        CallError as FiberCallError, Deadline, Fiber, RecvTimeout as FiberRecvTimeout,
        UnroutableDest as FiberUnroutableDest,
    };
    pub use erly_etf::Term as EtfTerm;
    pub use erly_symbols::{Atom, NodeName, Pid, Port, Ref};
}

pub mod host {
    //! Scheduler-level gen_server and supervisor integration.
    //!
    //! **Stability: internal.** Applications should spawn services, process
    //! tiers, and supervisors through [`Node`](crate::process::Node). This
    //! namespace is for runtime hosts that own a [`Scheduler`] and Tokio runtime
    //! handle.
    pub use dreamvm_host_runtime::{
        AutoShutdown, BeamMfa, Child, ChildFactory, ChildType, Hibernate, HibernateAfter, Modules,
        RestartStrategy, RestartType, Shutdown, SpecError, SupervisedChildSpec, SupervisorSpec,
        register_native_gen_server, spawn_gen_server, spawn_hibernating_gen_server,
        spawn_supervisor, spawn_typed_gen_server,
    };
    pub use dreamvm_sched::{ChildSpawnError, Scheduler};
    pub use erly_genserver_core::{
        CallReply, CastReply, ContinueReply, GenServer, GenServerError, InfoReply, SysReply,
        SystemMessage, Timeout, TimeoutTimer, TimerVerdict,
    };
    pub use erly_node_substrate::GenCallEnvelope;
    pub use erly_supervisor_host_core::ChildSpec;
}

pub mod imports {
    //! Calling BEAM from Rust: typed imports (from `dreamvm-nif`).
    //!
    //! **Stability: experimental.** The C4 import surface; the in-scheduler
    //! `Env` host (inline apply) lands with its tier.
    //!
    //! [`macro@beam_module`] over a `mod` of `#[import]` / `#[import(inline)]`
    //! signatures turns each into a typed call into a BEAM MFA -- eval-backed by
    //! default (crash-isolated, `06-imports.md` rung 0), inline on the caller's
    //! reductions with `#[import(inline)]` (rung 1). Every import returns
    //! `Result<T, `[`ImportError`]`>` because the boundary can fail. The call context
    //! is any [`ImportHost`](dreamvm_nif::imports::ImportHost) -- the C3
    //! [`Node`](crate::process::Node) off-VM, later an in-scheduler `Env` host.
    //!
    //! `ImportTargetStatus` is deliberately NOT re-exported: it is the answer an
    //! import-validation ORACLE returns, and the caller that supplies that oracle
    //! is the boot layer that owns the code server, never a native author.
    pub use dreamvm_nif::ImportError;
    pub use dreamvm_nif_derive::native_beam_module as beam_module;
}

pub mod config {
    //! Typed BEAM application config from Rust (from `dreamvm-nif`).
    //!
    //! **Stability: experimental.** The C6 `#[app_env]` surface; its
    //! boot-validation wiring lands with the first daemon-side consumer (the
    //! same consumer gate C4's imports carry).
    //!
    //! [`macro@app_env`] over a `mod` of `#[env]` signatures turns each into a
    //! typed `application:get_env` accessor -- the config twin of
    //! `#[beam_module]` / `#[import]` ([`imports`](crate::imports)). Reads are
    //! read-through (OTP's `ac_tab` is live, so a snapshot cache would hide a
    //! post-init `set_env`); [`AppEnvError`] is what a missing key or a decode
    //! failure surfaces as, and [`AppEnvHost`] is the read seam a call context
    //! implements.
    pub use dreamvm_nif::{AppEnvError, AppEnvHost};
    pub use dreamvm_nif_derive::native_app_env as app_env;
}

pub mod resources {
    //! Shared Rust state behind a BEAM handle (via `dreamvm-nif`).
    //!
    //! **Stability: experimental.** The resource surface grows with the
    //! Phase D tiers.
    //!
    //! A [`Resource`] wraps `Send + Sync + 'static` state. The
    //! [`macro@resource`] attribute implements [`NifResource`], and
    //! [`OnOwnerDown`] is the cleanup hook that fires when the owning process
    //! exits. [`ResourceRef`] is the type-erased handle stored in a BEAM term;
    //! [`ResourceError`] reports closed, poisoned, and mismatched handles.
    pub use dreamvm_nif::{
        NifResource, OnOwnerDown, Resource, ResourceError, ResourceRef, ResourceState,
    };
    pub use dreamvm_nif_derive::native_resource as resource;
}

pub mod introspection {
    //! Typed reads of the BEAM side from Rust -- the E3 introspection twin
    //! (from `dreamvm-bif-traits` + `dreamvm-host-runtime`).
    //!
    //! **Stability: experimental.** The E3 observability surface; grows as more
    //! typed reads land.
    //!
    //! Direct, typed reads with NO eval hop, in two caller contexts. On the
    //! scheduler thread, an [`Env`](crate::env::Env) reads the authoritative
    //! `ProcessTable` in place -- `env.registered()`, `env.nodes()`,
    //! `env.process_summary(pid)`, `env.memory()`, all returning the typed
    //! [`ProcessSummary`] / [`MemoryStats`] here. Off the VM, the same reads are
    //! a stated `SubstrateQuery` round-trip on the host substrate handle (a
    //! cross-process `process_info` is scheduler-owned state, so the honest form
    //! is a round-trip, never a racy raw read). For ETS, [`TypedTable::size`] /
    //! [`TypedTable::memory_words`] are the typed `ets:info` reads
    //! ([`TypedTableError`] on a decode/registry failure).
    //!
    //! Honesty rule (`08-observability.md`): every field is REAL VM-tracked
    //! state. Rust-side (system-heap) state is NOT here -- that lives in
    //! `dreamvm:native_info`, honestly labelled.
    pub use dreamvm_bif_traits::{MemoryStats, ProcessSummary};
    pub use dreamvm_host_runtime::{TypedTable, TypedTableError};
}

/// The curated author prelude: `use dreamvm_native::prelude::*;`.
///
/// Everything a native service author names, and nothing they do not. Glob it
/// at the top of a module. Upstream internals -- the codec's `EncodeExt` /
/// `encode_to_term` / `__private`, the messaging `gen_call_send` wire helper,
/// and the runtime-implementor traits (`BifProcess` / `SchedulingPolicy` /
/// `ExportLookup`) -- are deliberately absent; they are seams for the runtime
/// and the `#[bif]` macro, not for you.
///
/// The prelude is exactly the UNION of the tiered modules above -- a law, not a
/// convention: `cargo xtask surface-inventory` fails if the two ever diverge.
/// The re-export modules organise the surface by subsystem and carry its tiers;
/// the prelude is the one glob that names all of it. An item exported by a
/// module but missing here would be surface an author cannot reach by following
/// the documented path, which is the same as not shipping it.
pub mod prelude {
    pub use crate::bif::{CancelToken, EnvOps, Exception, NativeOutcome, ReprView, Term, bif};
    pub use crate::codec::{
        BeamException, BigInt, Bytes, ConvError, Decode, DecodeRef, Encode, ExceptionClass,
        Inspect, IoData, OwnedTerm, TermBuilder, TermRef,
    };
    pub use crate::config::{AppEnvError, AppEnvHost, app_env};
    pub use crate::embed::{
        ApplicationBundle, ApplicationBundleError, BeamEnvironment, BeamEnvironmentError,
        BootError, Dream, DreamConfig, EmbeddedApplication, RuntimeArchiveError, RuntimeBundle,
        RuntimeBundleError, RuntimeProfile, ShutdownOutcome,
    };
    pub use crate::env::{BifEnv, CanSuspend, Env, IsSuspendable, NoSuspend, Pole};
    pub use crate::imports::{ImportError, beam_module};
    pub use crate::interception::register_nif_interception;
    pub use crate::introspection::{MemoryStats, ProcessSummary, TypedTable, TypedTableError};
    pub use crate::messaging::{
        Delivery, Dest, DestError, IntoDest, OffHeapTerm, ReplyError, ReplyTo, Request, classify,
    };
    pub use crate::process::{
        AsyncCtx, Atom, AutoShutdown, CallError, Child, ChildType, Deadline, EtfTerm,
        EvalDispatchError, EvalError, ExitReason, ExitReasonExt, Fiber, FiberCallError,
        FiberRecvTimeout, FiberUnroutableDest, HandleCall, IntoNodeDest, Modules, NativeFiber,
        NoMessage, Node, NodeDest, NodeDestError, NodeName, Pid, Port, ProcessHandle, ProcessSpec,
        RecvTimeout, Ref, ResolveError, RestartStrategy, RestartType, SendError, Shutdown,
        SpawnError, SpawnProcessError, SpecError, SupervisorSpec, ThreadCtx, TypedAction,
        TypedCallReply, TypedGenServer, calls, register_native_fiber,
        register_native_typed_gen_server,
    };
    pub use crate::resources::{
        NifResource, OnOwnerDown, Resource, ResourceError, ResourceRef, ResourceState, resource,
    };
}
