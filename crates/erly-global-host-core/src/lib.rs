//! Host an OTP `global` name registry on a Rust-side BEAM node, against
//! any runtime that implements [`NodeSubstrate`].
//!
//! [`GlobalHost`] is a local name-to-pid registry in the style of OTP's
//! `global` module: `register_name`, `unregister_name`, `whereis_name`,
//! and `send`. The host is a pure data structure that queries the
//! substrate per operation for pid liveness and local/remote routing;
//! it holds no mailbox, no self pid, and no runtime of its own.
//!
//! ## Quick start
//!
//! The host needs a concrete [`NodeSubstrate`] to query for liveness and
//! to deliver messages. `erly-node-blocking` and `erly-node-tokio`
//! implement it directly; a bring-your-own runtime implements the trait
//! once.
//!
//! ```ignore
//! use erly_etf::Term;
//! use erly_global_host_core::GlobalHost;
//! use erly_symbols::Atom;
//!
//! // `substrate` is whatever runtime implements NodeSubstrate
//! // (erly-node-blocking, erly-node-tokio, or a BYO substrate).
//! let mut global = GlobalHost::new();
//!
//! let name = Term::Atom(Atom::known("logger"));
//!
//! // Register a live local pid. The substrate is consulted so a name
//! // previously held by a dead local pid is treated as free.
//! global.register_name(name.clone(), logger_pid, &substrate)?;
//!
//! // Resolve the name back to a pid (None if the holder has died).
//! assert_eq!(global.whereis_name(&substrate, &name), Some(logger_pid));
//!
//! // Send a message to whichever pid holds the name.
//! global.send(&mut substrate, &name, Term::Atom(Atom::known("rotate")))?;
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
//! bring-your-own-runtime consumer implements the trait once and gets
//! the host with no runtime porting effort.
//!
//! ## Main types
//!
//! - [`GlobalHost`] - the registry handle. Construct with
//!   [`GlobalHost::new`] (OTP default: one pid holds at most one name)
//!   or [`GlobalHost::new_allowing_multi_name`] (OTP
//!   `global_multi_name_action = allow`).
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
//! **Lazy cleanup.** The host does not monitor registered processes.
//! A name held by a dead local pid is filtered out on the read path
//! (`whereis_name` returns `None`, `send` returns `NotRegistered`) and
//! overwritten on a subsequent `register_name`, but `registered_names`
//! and `registered_count` still include the stale entry until then.
//!
//! [`NodeSubstrate`]: erly_node_substrate::NodeSubstrate

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;

pub use error::GlobalHostError;
pub use host::GlobalHost;
