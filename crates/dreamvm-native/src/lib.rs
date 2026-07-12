//! # dreamvm-native -- the DREAM native SDK
//!
//! One dependency, the whole Erlang/OTP interop surface. If you are a Rust
//! developer meeting DREAM, this crate is your front door: add it to
//! `[dependencies]`, add [`dreamvm-test`] to `[dev-dependencies]`, and reach
//! everything through the [`prelude`].
//!
//! ```
//! use dreamvm_native::prelude::*;
//! ```
//!
//! DREAM lets you keep Rust -- your types, your crates, your `?` -- while your
//! code lives as a full BEAM citizen: a process with a pid you can link,
//! monitor, and supervise, a mailbox that carries calls, casts, signals, and
//! cluster events, and let-it-crash failure that a supervisor recovers. The
//! long-form orientation is `docs/rust-interop/11-coming-from-rust.md`; this
//! page is the map, not the territory -- it points at the guides rather than
//! duplicating them.
//!
//! ## The surface, in five moves
//!
//! 1. **Your types are protocols.** Put `#[derive(Encode, Decode)]` on the
//!    structs and enums you would have written anyway; structs become maps,
//!    enums become tagged tuples -- idiomatic on the Elixir side with zero
//!    schema. Byte buffers want [`Bytes`], not `Vec<u8>` (which is a LIST).
//!    See [`codec`].
//! 2. **Define a request once.** `#[derive(Request)]` with `#[reply(T)]`
//!    names one call shape every caller tier speaks; a [`Delivery`] match arm
//!    handles a native `.call()` and an Elixir `GenServer.call` the same way,
//!    and a [`ReplyTo`] is DATA you can stash and answer later. See
//!    [`messaging`].
//! 3. **Your call context is [`Env`].** The one privileged seam -- sends,
//!    monitors, registration, the suspend verbs -- typed by a pole so the
//!    compiler knows whether you may suspend ([`CanSuspend`]) or not
//!    ([`NoSuspend`], the `#[bif]` pole). See [`env`].
//! 4. **Run as a supervised service.** Implement the [`TypedGenServer`]
//!    callbacks -- `handle_call` receives a decoded request and returns a typed
//!    reply, so ONE protocol serves an Elixir caller, a native `Node::call`, and
//!    the service alike -- and call [`spawn_typed_gen_server`]; build a tree with
//!    [`spawn_supervisor`]. Reachable from BEAM by an ordinary `gen_server:call`
//!    to its registered name. The raw [`GenServer`] callbacks (over `EtfTerm`)
//!    sit underneath for zero-conversion hosts. See [`process`].
//! 5. **Own external state safely.** A [`Resource`] wraps `Send + Sync` Rust
//!    state behind a BEAM handle with an [`OnOwnerDown`] cleanup hook. See
//!    [`resources`].
//!
//! ## Testing
//!
//! [`dreamvm-test`] is the dev-dependency companion: boot a headless VM in
//! your own tests, load `.beam` fixtures, and replay differential oracles --
//! no cluster, no daemon. See `docs/rust-interop/07-assembly.md`.
//!
//! ## Stability
//!
//! The whole v0.8 interop surface is pre-1.0 and unshipped, so nothing here
//! is `stable` yet. Each re-export module's header names its tier:
//! `candidate` (settled) or `experimental` (still growing).
//!
//! The tiers are CHECKED, not decorative (E3b): `cargo xtask surface-inventory`
//! parses these headers to render `docs/rust-interop/16-surface-inventory.md`
//! and fails the gate if a module ships untiered, if the page drifts, or if the
//! [`prelude`] ever stops being exactly the union of the modules below.
//!
//! The author surface is **pure assembly**: this crate re-exports the APIs owned
//! by the component crates. Its only private module provides stable paths for
//! generated code; no runtime behaviour lives here.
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
    pub use dreamvm_messaging as messaging;
    pub use dreamvm_nif as nif;
    pub use dreamvm_nif::__private::resources;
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
    //! copying; [`BigInt`] carries arbitrary-precision integers; [`ConvError`]
    //! is the decode-failure reason.
    //!
    //! [`Inspect`] (`#[derive(Inspect)]`) is the observability sibling: it
    //! renders a process's state as a map for `dreamvm_native:get_state/1` / the
    //! crash dump, with `#[inspect(redact)]` fields hidden behind `'$redacted'`.
    pub use dreamvm_nif::traits::{Decode, DecodeRef, Encode, Inspect};
    pub use dreamvm_nif::{BigInt, Bytes, ConvError, IoData, TermRef};
    pub use dreamvm_nif_derive::{
        NativeDecode as Decode, NativeDecodeRef as DecodeRef, NativeEncode as Encode,
        NativeInspect as Inspect,
    };
}

pub mod messaging {
    //! The typed mailbox vocabulary (from `dreamvm-messaging`).
    //!
    //! **Stability: experimental.** The C-phase messaging surface, still
    //! growing (the Node handle + kernel-event deliveries land alongside).
    //!
    //! [`Delivery`] is the OTP envelope unwrapped exactly once -- one match
    //! for calls, casts, and (later) signals and cluster events; [`classify`]
    //! is that unwrap. [`Request`] (with the `#[reply(T)]` derive) defines a
    //! call shape once; [`ReplyTo`] is the reply capability as DATA. [`Dest`]
    //! / [`IntoDest`] are the OTP destination grammar; [`DestError`] /
    //! [`ReplyError`] are what you match on when they fail.
    pub use dreamvm_messaging::traits::Request;
    pub use dreamvm_messaging::{
        Delivery, Dest, DestError, IntoDest, OffHeapTerm, ReplyError, ReplyTo, classify,
    };
    pub use dreamvm_nif_derive::NativeRequest as Request;
}

pub mod env {
    //! The native call context and its suspend poles (from
    //! `dreamvm-bif-traits`).
    //!
    //! **Stability: candidate.** The typestate Env facade; the pole model is
    //! settled.
    //!
    //! [`Env`] is the one privileged seam a native body reaches through, typed
    //! by a pole: [`CanSuspend`] (the fiber / in-scheduler receiver, may
    //! suspend) or [`NoSuspend`] (the `#[bif]` pole, may not). [`BifEnv`] is
    //! the `NoSuspend` spelling. [`Pole`] and [`IsSuspendable`] are the
    //! governing marker traits; the suspend verbs are gated on the latter.
    pub use dreamvm_bif_traits::pole::{CanSuspend, IsSuspendable, NoSuspend, Pole};
    pub use dreamvm_bif_traits::{BifEnv, Env};
}

pub mod embed {
    //! Embedded mode: a DREAM VM inside YOUR binary (from
    //! `dreamvm-host-runtime`; `docs/rust-interop/14-embedding.md`).
    //!
    //! **Stability: experimental.** The E7 rung-1 (headless) surface; the
    //! cluster-citizen `node()` profile rides the dist-in-headless follow-on
    //! (the 10-increments E7 STATUS names it).
    //!
    //! [`Dream::start`] boots a VM on your config ([`DreamConfig::headless`],
    //! with `tokio_handle` / `thread_ceiling` builders), [`Dream::node`]
    //! hands you the typed [`Node`](crate::process::Node) door, and
    //! [`Dream::stop`] tears down cleanly. The 14-embedding spelling
    //! `dreamvm::Dream` resolves HERE (the SDK is the embedder's one
    //! dependency); the type's home crate is layering-derived
    //! (`docs/crates/dreamvm-host-runtime.md`).
    pub use dreamvm_host_runtime::{BootError, Dream, DreamConfig};
}

pub mod process {
    //! The process homes: supervised gen_server + supervisor (from
    //! `dreamvm-host-runtime` + the erly cores).
    //!
    //! **Stability: experimental.** The typed and raw service homes plus the
    //! async, thread, and fiber process tiers are available and still evolving.
    //!
    //! ## The bare process tiers (async + thread + fiber)
    //!
    //! For a native process that is NOT gen_server-shaped -- an I/O fan-out loop,
    //! a blocking-C-library driver, a latency-coupled receive loop -- reach for
    //! [`ProcessSpec`]. `async_fn` is a Home 3 tokio task, `thread` a Home 4
    //! bounded-pool OS thread, `sync` a Home 2 VM-owned FIBER (a coroutine stack
    //! that runs IN the scheduler); each IS a pid with the full mailbox, links,
    //! monitors, and supervision. The async/thread body waits on its mailbox
    //! ([`AsyncCtx`] / [`ThreadCtx`]: `recv` into a
    //! [`Delivery`](crate::messaging::Delivery), the thread tier adding
    //! [`recv_timeout`](ThreadCtx::recv_timeout) / [`RecvTimeout`]); the fiber
    //! body's ONE argument is [`Fiber`], with straight-line receive verbs
    //! (`fib.recv()` / [`recv_for`](Fiber::recv_for) with a [`Deadline`] /
    //! `recv_refs` / `sleep`) instead of a callback state machine. All answer a
    //! `Delivery::Call` off-`Env` via
    //! [`reply_via`](crate::messaging::ReplyTo::reply_via) + a captured [`Node`]
    //! (the fiber has no `Env`/effect surface in this increment). The body
    //! returns `Result<(), `[`ExitReason`]`>` -- the closure's return IS the exit
    //! reason ([`ExitReasonExt`] adds `shutdown`/`stop`). Spawn through
    //! [`Node::spawn_async`] / [`Node::spawn_thread`] / [`Node::spawn_sync`] (a
    //! [`SpawnProcessError`] on init failure / timeout / a saturated pool).
    //!
    //! ## Typed callbacks (reach for these first)
    //!
    //! Implement [`TypedGenServer`] and call [`spawn_typed_gen_server`]: the
    //! callbacks speak the [`codec`](crate::codec), not raw terms. `handle_call`
    //! receives a decoded [`Request`](crate::messaging::Request) and returns a
    //! [`TypedCallReply`]; `handle_cast` / `handle_info` receive decoded protocol
    //! values; the REQUIRED [`handle_foreign`](TypedGenServer::handle_foreign)
    //! arm absorbs the open world without crashing the service. One protocol
    //! definition serves an Elixir caller, a native `Node::call`, AND the service
    //! -- end to end (v0.8 C2b closed the two-term-worlds gap).
    //!
    //! ## Raw callbacks (the additive layer underneath)
    //!
    //! [`spawn_typed_gen_server`] is a thin adapter over [`spawn_gen_server`],
    //! which hosts the raw [`GenServer`] callbacks directly -- returning
    //! [`CallReply`] / [`CastReply`] / [`InfoReply`] / [`ContinueReply`] /
    //! [`SysReply`], with the [`Timeout`] receive-timeout leg. Those callbacks
    //! speak [`EtfTerm`] + [`GenCallEnvelope`] (the erly term world), not the
    //! codec. A first-party host that wants zero-conversion term access uses this
    //! layer; most authors want the typed layer above it. [`spawn_supervisor`]
    //! builds a tree from [`SupervisedChildSpec`]s ([`ChildSpec`] metadata +
    //! [`ChildFactory`], with the named [`RestartStrategy`]).
    //!
    //! [`Atom`], [`NodeName`], [`Pid`], [`Port`], and [`Ref`] are the identity
    //! types the host API speaks.
    //! [`Scheduler`] and [`ChildSpawnError`] appear in the spawn / factory
    //! signatures; a VM to spawn INTO comes from
    //! [`dreamvm-test`](https://docs.rs/dreamvm-test) in tests and the `Node`
    //! handle (increment C3) in production -- the SDK re-exports the types so
    //! a factory closure can be spelled, but does not own VM construction.
    pub use dreamvm_host_runtime::{
        AsyncCtx, CallError, ChildFactory, EvalDispatchError, EvalError, ExitReason, ExitReasonExt,
        ForeignReply, NativeFiber, Node, ProcessSpec, RecvTimeout, ResolveError, SendError,
        SpawnError, SpawnProcessError, SupervisedChildSpec, ThreadCtx, TypedCallReply,
        TypedGenServer, spawn_gen_server, spawn_supervisor, spawn_typed_gen_server,
    };
    pub use dreamvm_host_runtime::{
        register_native_fiber, register_native_gen_server, register_native_typed_gen_server,
    };
    // The fiber (`sync`) tier's body handle + verbs (v0.8 D3). The fiber's own
    // receive-timeout is re-exported as `FiberRecvTimeout` to disambiguate from
    // the thread tier's channel-backed `RecvTimeout` (which also carries
    // `Closed` -- a fiber's mailbox never closes, so its timeout is unit).
    pub use dreamvm_fiber::{
        CallError as FiberCallError, Deadline, Fiber, RecvTimeout as FiberRecvTimeout,
        UnroutableDest as FiberUnroutableDest,
    };
    pub use dreamvm_sched::{ChildSpawnError, Scheduler};
    pub use erly_etf::Term as EtfTerm;
    pub use erly_genserver_core::{
        CallReply, CastReply, ContinueReply, GenServer, GenServerError, InfoReply, SysReply,
        SystemMessage, Timeout, TimeoutTimer, TimerVerdict,
    };
    pub use erly_node_substrate::GenCallEnvelope;
    pub use erly_supervisor_host_core::{ChildSpec, RestartStrategy};
    pub use erly_symbols::{Atom, NodeName, Pid, Port, Ref};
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
    //! `Result<T, `[`ImportError`]`<E>>`; a bare `-> T` uses the uninhabited
    //! [`NoError`], so only the infrastructure arm can occur. The call CONTEXT
    //! is any [`ImportHost`](dreamvm_nif::imports::ImportHost) -- the C3
    //! [`Node`](crate::process::Node) off-VM, later an in-scheduler `Env` host.
    //!
    //! `ImportTargetStatus` is deliberately NOT re-exported: it is the answer an
    //! import-validation ORACLE returns, and the caller that supplies that oracle
    //! is the boot layer that owns the code server, never a native author.
    pub use dreamvm_nif::ImportError;
    pub use dreamvm_nif::NoError;
    pub use dreamvm_nif::imports::ImportInfraError;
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
    pub use crate::codec::{
        BigInt, Bytes, ConvError, Decode, DecodeRef, Encode, Inspect, IoData, TermRef,
    };
    pub use crate::config::{AppEnvError, AppEnvHost, app_env};
    pub use crate::embed::{BootError, Dream, DreamConfig};
    pub use crate::env::{BifEnv, CanSuspend, Env, IsSuspendable, NoSuspend, Pole};
    pub use crate::imports::{ImportError, ImportInfraError, NoError, beam_module};
    pub use crate::introspection::{MemoryStats, ProcessSummary, TypedTable, TypedTableError};
    pub use crate::messaging::{
        Delivery, Dest, DestError, IntoDest, OffHeapTerm, ReplyError, ReplyTo, Request, classify,
    };
    pub use crate::process::{
        AsyncCtx, Atom, CallError, CallReply, CastReply, ChildFactory, ChildSpawnError, ChildSpec,
        ContinueReply, Deadline, EtfTerm, EvalDispatchError, EvalError, ExitReason, ExitReasonExt,
        Fiber, FiberCallError, FiberRecvTimeout, FiberUnroutableDest, ForeignReply,
        GenCallEnvelope, GenServer, GenServerError, InfoReply, NativeFiber, Node, NodeName, Pid,
        Port, ProcessSpec, RecvTimeout, Ref, ResolveError, RestartStrategy, Scheduler, SendError,
        SpawnError, SpawnProcessError, SupervisedChildSpec, SysReply, SystemMessage, ThreadCtx,
        Timeout, TimeoutTimer, TimerVerdict, TypedCallReply, TypedGenServer, register_native_fiber,
        register_native_gen_server, register_native_typed_gen_server, spawn_gen_server,
        spawn_supervisor, spawn_typed_gen_server,
    };
    pub use crate::resources::{
        NifResource, OnOwnerDown, Resource, ResourceError, ResourceRef, ResourceState, resource,
    };
}
