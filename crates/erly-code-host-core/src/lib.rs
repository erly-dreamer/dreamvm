//! Answer `code:get_object_code/1` and `code:all_loaded/0` queries from
//! peer BEAM nodes against a Rust-supplied module table.
//!
//! Where `erly-code` lets a Rust tool *call out* to a remote BEAM node's
//! `code` module, this crate lets a Rust-side BEAM node *be* the thing
//! that answers code-loading queries from its peers. It provides
//! [`CodeHost<M>`] -- a `code_server` host generic over any
//! [`NodeSubstrate`] -- together with
//! [`ModuleEntry`], [`CodeHostError`], and [`CodeHostEvent`].
//!
//! ## Quick start
//!
//! The host is generic over a substrate: you construct it with your
//! concrete substrate (blocking or tokio) and drive it from your event
//! loop.
//!
//! ```ignore
//! use erly_code_host_core::{CodeHost, ModuleEntry};
//! use erly_symbols::Atom;
//!
//! let modules = vec![ModuleEntry {
//!     module: Atom::known("mymod"),
//!     object_code: beam_bytes.to_vec(),
//!     source_path: "/srv/beam/mymod.beam".into(),
//! }];
//! let mut host = CodeHost::with_substrate(&mut substrate, modules)?;
//!
//! // In the drive loop, when a code-server request arrives:
//! if let Some(event) = host.handle_event(&mut substrate, substrate_event)? {
//!     // event is CodeHostEvent::Replied { caller }
//! }
//! ```
//!
//! The `blocking` and `tokio` sibling crates provide ready-made drive
//! loops. Use this core crate directly only if you have a custom
//! substrate.
//!
//! ## Background
//!
//! OTP's `code` module is fronted by a registered `code_server` process
//! that answers `code:get_object_code/1` (used by peer nodes that lazily
//! pull a module's BEAM bytes), `code:all_loaded/0`, and the internal
//! `{code_call, Pid, Req}` protocol that local processes use. A
//! Rust-side BEAM node that wants peers to be able to call
//! `code:get_object_code(mymod)` against it must answer those queries.
//!
//! If you are coming from Rust and have not worked with BEAM: in Erlang,
//! code loading is mediated by a registered process (the `code_server`),
//! not a direct call. When a BEAM process (including one on a peer node)
//! calls `code:get_object_code(mymod)`, the request lands in the
//! `code_server`'s mailbox; the server looks up the module and replies
//! with `{Module, Binary, Filename}`. This crate implements the server
//! side of that exchange against a table you supply at construction.
//!
//! **Substrate-generic** means the host logic does not depend on a
//! specific runtime. The `NodeSubstrate` trait supplies the primitives
//! the host needs (send to mailbox, spawn a process, reply to a
//! gen_call). The blocking and tokio crates provide concrete substrate
//! implementations; a caller with a custom runtime implements the trait
//! once and gets the code host with no runtime porting effort.
//!
//! ## Main types
//!
//! - [`CodeHost`] - the host handle. Construct via
//!   [`CodeHost::with_substrate`]. Drive via [`CodeHost::handle_event`]
//!   in your event loop.
//! - [`ModuleEntry`] - one entry in the caller-supplied module table
//!   (module atom, BEAM bytes, source path).
//! - [`CodeHostEvent`] - surfaced to the drive loop when a
//!   `{code_call, ...}` message is dispatched and a reply is sent.
//! - [`CodeHostError`] - typed errors from substrate operations
//!   (pid allocation, name registration, send, gen_call reply).
//!
//! ## Related crates
//!
//! - `erly-code-host-blocking` - blocking drive loop over
//!   `erly-node-blocking`.
//! - `erly-code-host-tokio` - async drive loop over `erly-node-tokio`.
//! - `erly-code` - the client-side codec (queries a *remote* BEAM node's
//!   code module).
//! - `erly-node-substrate` - the runtime abstraction this host is
//!   generic over.
//!
//! ## Runtime stance
//!
//! Substrate-generic. No direct runtime dependency; the host calls
//! `NodeSubstrate` methods for mailbox delivery, process spawning, and
//! gen_call replies. The module table is read-only: the host serves the
//! snapshot you supply at construction and does not support dynamic
//! loading or unloading.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;
mod module_table;

pub use error::CodeHostError;
pub use host::{CodeHost, CodeHostEvent};
pub use module_table::ModuleEntry;

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
//
// `NodeSubstrate` is re-exported as an *authoring* surface -- a
// bring-your-own-runtime caller writes `impl NodeSubstrate for MyNode`
// against this root -- so the vocabulary of the trait's own methods
// comes with it: `GenCallEnvelope`, `LinkTarget`, `SendTarget`,
// `SpawnOptions`, `SpawnResponse`, `TimerError`, `MonitorTarget` and
// `Ref`.
pub use erly_etf::Term;
pub use erly_node_substrate::{
    GenCallEnvelope, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions, SpawnResponse,
    SubstrateEvent, TimerError,
};
pub use erly_symbols::{Atom, MonitorTarget, Pid, Ref};
