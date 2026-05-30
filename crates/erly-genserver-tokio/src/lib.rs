//! `gen_server`-style callback model for tokio async Rust-side BEAM processes.
//!
//! An [`AsyncGenServer`] callback implementation drives an async message loop as
//! a tokio task. The task receives from an [`AsyncMailbox`](erly_node_tokio::AsyncMailbox) and dispatches each
//! event to the appropriate callback:
//!
//! - [`AsyncGenServer::handle_call`] for `MailboxEvent::GenCall` (node-decoded
//!   inbound `'$gen_call'` envelopes) and as a fallback for `'$gen_call'` terms
//!   that arrive as raw `MailboxEvent::Message` (local delivery paths).
//! - [`AsyncGenServer::handle_cast`] for `{'$gen_cast', Msg}` envelopes.
//! - [`AsyncGenServer::handle_info`] for all other `MailboxEvent::Message` terms.
//!
//! The process is spawned via [`spawn_genserver`], which allocates a local pid,
//! registers it under a name, and launches the drive loop as a tokio task.
//!
//! # Differences from the blocking sibling
//!
//! - Callbacks are `async fn`. The drive loop is a tokio task, not a consumer-
//!   supplied thread.
//! - `sys:` message handling is omitted (the `AsyncGenServer` trait has no
//!   `handle_sys`; `MailboxEvent::SysCall` is silently dropped). Adding
//!   `handle_sys` to the async trait is follow-on work.
//! - `EXIT` signals arrive as `MailboxEvent::Exit` when the mailbox has
//!   `trap_exit = true`; they are surfaced to `handle_info` as the canonical
//!   `{'EXIT', From, Reason}` term, matching the blocking sibling's behaviour.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `erly-node-tokio` (layer 7). See `docs/crates/erly-genserver-tokio.md`
//! for full scope.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod callback;
mod drive;
mod error;

pub use callback::{CallReply, CastReply, InfoReply};
pub use drive::{AsyncGenServer, spawn_genserver};
pub use error::GenServerError;
