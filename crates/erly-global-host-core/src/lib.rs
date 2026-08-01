//! Host an OTP `global` name registry on a Rust-side BEAM node, against
//! any runtime that implements [`NodeSubstrate`].
//!
//! [`GlobalHost`] is a local name-to-pid registry in the style of OTP's
//! `global` module: `register_name`, `unregister_name`, `whereis_name`,
//! and `send`. The host owns a local pid and a mailbox so it can monitor
//! the processes it registers; everything else it needs -- pid liveness,
//! local/remote routing, message delivery -- it asks the substrate for,
//! per operation. It brings no runtime of its own.
//!
//! ## Quick start
//!
//! The host needs a concrete [`NodeSubstrate`] to spawn its own pid, to
//! query for liveness, and to deliver messages. `erly-node-blocking` and
//! `erly-node-tokio` implement it directly; a bring-your-own runtime
//! implements the trait once.
//!
//! ```ignore
//! use erly_etf::Term;
//! use erly_global_host_core::GlobalHost;
//! use erly_symbols::Atom;
//!
//! // `substrate` is whatever runtime implements NodeSubstrate
//! // (erly-node-blocking, erly-node-tokio, or a BYO substrate).
//! let mut global = GlobalHost::with_substrate(&mut substrate)?;
//!
//! let name = Term::Atom(Atom::known("logger"));
//!
//! // Register a live local pid. The substrate is consulted so a name
//! // previously held by a dead local pid is treated as free, and a
//! // monitor is taken so the holder's exit frees the name.
//! global.register_name(&mut substrate, name.clone(), logger_pid)?;
//!
//! // Resolve the name back to a pid (None if the holder has died).
//! assert_eq!(global.whereis_name(&substrate, &name), Some(logger_pid));
//!
//! // Send a message to whichever pid holds the name.
//! global.send(&mut substrate, &name, Term::Atom(Atom::known("rotate")))?;
//!
//! // Drive loop: feed the host's mailbox back in so a holder's exit
//! // deletes its registration (OTP's del_name/2).
//! global.handle_event(event);
//! ```
//!
//! ## Background
//!
//! OTP's `global` module maintains a name-to-pid registry so processes
//! can address each other by name (`logger`, `sup`, ...) rather than by
//! raw pid. The full OTP implementation keeps the registry consistent
//! across the cluster via a distributed lock-set protocol, and
//! `global:send/2` resolves a name to its current owner anywhere in the
//! cluster.
//!
//! If you are coming from Rust and have not worked with BEAM: a *pid*
//! is the address of a process (a handle akin to a remote reference to
//! a tokio task, but reachable from any node in the cluster); a *name*
//! is an alias for a pid, registered so other processes can address the
//! holder without knowing its pid value. `global` is the namespace for
//! those aliases. This crate implements the **local-node slice**: a
//! name registered here is only resolvable here, and `send` delivers
//! only to locally-registered pids.
//!
//! **Substrate-generic** means the host logic does not depend on a
//! specific runtime. The [`NodeSubstrate`] trait supplies the
//! primitives the host needs (test pid liveness, classify
//! local-vs-remote, deliver a message). The blocking and tokio sibling
//! crates provide concrete substrate implementations; a
//! bring-your-own-runtime caller implements the trait once and gets
//! the host with no runtime porting effort.
//!
//! ## Main types
//!
//! - [`GlobalHost`] - the registry handle. Construct with
//!   [`GlobalHost::with_substrate`] (the substrate spawns the host's pid
//!   and mailbox) or [`GlobalHost::with_pid`] (bind to a pid and mailbox
//!   the caller already owns -- for a substrate whose `spawn_local` only
//!   mints an identity). Each has an
//!   `..._allowing_multi_name` counterpart for OTP
//!   `global_multi_name_action = allow`; the plain form is OTP's default
//!   of one name per pid. Drive it by feeding [`GlobalHost::mailbox`]
//!   events to [`GlobalHost::handle_event`].
//! - [`GlobalHostError`] - typed errors from `register_name` and `send`.
//!   Names are arbitrary [`erly_etf::Term`] values; the error carries
//!   them boxed to keep `Result<_, GlobalHostError>` cheap.
//!
//! ## Related crates
//!
//! - `erly-global-host-blocking` - drive loop over `erly-node-blocking`.
//! - `erly-global-host-tokio` - async drive loop over `erly-node-tokio`.
//! - `erly-global` - the client-side codec for querying a *remote* BEAM
//!   node's `global` module.
//! - `erly-node-substrate` - the runtime abstraction this host is
//!   generic over.
//!
//! ## Runtime stance and limitations
//!
//! Substrate-generic. No direct runtime dependency; the host calls
//! [`NodeSubstrate`] methods for liveness checks, local/remote routing,
//! and message delivery.
//!
//! **Local-node only.** `whereis_name` resolves only names registered
//! on this host; `send` delivers only to locally-registered pids.
//! Remote registrations are not visible and are not advertised to
//! peers. The full OTP `global` cluster-wide protocol (distributed
//! lock-set, name-collision resolution, `lock_set` / `async_del_name`)
//! is out of scope for this crate.
//!
//! **Driver-pumped cleanup.** The host monitors every local pid it
//! registers, as OTP's `insert_global_name/6` does, and deletes the
//! registration when the driver feeds the resulting `MonitorDown` to
//! `handle_event` -- OTP's `del_name/2`. Cleanup is therefore only as
//! prompt as the drive loop. Between the exit and the pumped event, and
//! permanently for a pid that was already dead at registration time, the
//! read path still applies OTP's lazy `where/1` gate: `whereis_name`
//! returns `None`, `send` returns `NotRegistered`, and a subsequent
//! `register_name` overwrites, while `registered_names` /
//! `registered_count` report the raw entry.
//!
//! **Remote pids are not monitored.** Liveness of a pid on another node
//! is that node's concern, matching the read path, which returns remote
//! pids without a liveness check. A remote registration is released only
//! by `unregister_name` or by being overwritten.
//!
//! [`NodeSubstrate`]: erly_node_substrate::NodeSubstrate

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;

pub use error::GlobalHostError;
pub use host::GlobalHost;
// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given -- `SubstrateEvent` is the argument type of the
// public `GlobalHost::handle_event`.
//
// `NodeSubstrate` is re-exported as an *authoring* surface -- a
// bring-your-own-runtime caller writes `impl NodeSubstrate for MyNode`
// against this root -- so the vocabulary of the trait's own methods
// comes with it: `GenCallEnvelope`, `LinkTarget`, `SendTarget`,
// `SpawnOptions`, `SpawnResponse`, `TimerError`, `Atom`,
// `MonitorTarget` and `Ref`.
pub use erly_etf::Term;
pub use erly_node_substrate::{
    GenCallEnvelope, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions, SpawnResponse,
    SubstrateEvent, TimerError,
};
pub use erly_symbols::{Atom, MonitorTarget, Pid, Ref};
