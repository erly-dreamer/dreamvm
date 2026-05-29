//! `gen_server`-style callback model for blocking Rust-side BEAM processes.
//!
//! A [`GenServer`] callback implementation drives a message loop on a
//! consumer-supplied worker thread. The thread receives from a [`Mailbox`](erly_node_blocking::Mailbox)
//! and dispatches each event to the appropriate callback:
//!
//! - [`GenServer::handle_call`] for `MailboxEvent::GenCall` (inbound
//!   `gen_server:call` requests from OTP peers or other hosted processes).
//! - [`GenServer::handle_cast`] for `MailboxEvent::Message` shaped as a
//!   `{'$gen_cast', Msg}` envelope.
//! - [`GenServer::handle_info`] for all other `MailboxEvent::Message` terms.
//! - [`GenServer::handle_sys`] for `MailboxEvent::SysCall` (inbound `sys:`
//!   protocol messages such as `sys:get_state`, `sys:get_status`).
//!
//! The process is spawned via [`spawn_genserver`], which allocates a local pid,
//! registers it under a name, and runs the drive loop on a thread you supply.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `erly-node-blocking` (layer 7). See `docs/crates/erly-genserver-blocking.md`
//! for full scope.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod callback;
mod drive;
mod error;

pub use callback::{CallReply, CastReply, GenServer, InfoReply, SysReply};
pub use drive::{run_drive_loop, spawn_genserver};
pub use error::GenServerError;
