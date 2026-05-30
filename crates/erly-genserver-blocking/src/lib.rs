//! `gen_server`-style callback model for Rust-side BEAM processes, generic over
//! the [`NodeSubstrate`](erly_node_substrate::NodeSubstrate) seam (ADR 0034).
//!
//! A [`GenServer`] callback implementation drives a message loop over a
//! substrate. Each driver-fed [`SubstrateEvent`](erly_node_substrate::SubstrateEvent)
//! dispatches to the appropriate callback:
//!
//! - [`GenServer::handle_call`] for `SubstrateEvent::GenCall` (inbound
//!   `gen_server:call` requests from OTP peers or other hosted processes).
//! - [`GenServer::handle_cast`] for `SubstrateEvent::Message` shaped as a
//!   `{'$gen_cast', Msg}` envelope.
//! - [`GenServer::handle_info`] for all other `SubstrateEvent::Message` terms
//!   (and the `EXIT` / `DOWN` / `nodeup` / `nodedown` synthesised messages).
//! - [`GenServer::handle_sys`] for `SubstrateEvent::SysCall` (inbound `sys:`
//!   protocol messages such as `sys:get_state`, `sys:get_status`).
//!
//! # Substrate-neutral surface vs the blocking driver
//!
//! The gen_server model is split so a bring-your-own-runtime consumer (DREAM)
//! reuses it unchanged:
//!
//! - [`spawn_genserver`], [`dispatch_event`], and [`apply_outcome`] are
//!   **generic over `NodeSubstrate`**. `spawn_genserver` runs the
//!   OTP-faithful `gen_server:init_it/6` sequence (spawn the named pid,
//!   `G::init`, tear down via `NodeSubstrate::terminate_local` on init
//!   failure) over the substrate. `dispatch_event` maps one `SubstrateEvent`
//!   through the callbacks into an [`Outcome`] (no I/O); `apply_outcome`
//!   performs the reply I/O the outcome carries via
//!   `NodeSubstrate::reply_gen_call`.
//! - [`run_drive_loop`] is the **concrete blocking convenience driver**: it
//!   owns the wait (`Mailbox::recv`) against `erly-node-blocking`'s `Node`,
//!   converts each `MailboxEvent` into a `SubstrateEvent`, and threads it
//!   through `dispatch_event` + `apply_outcome`. A foreign substrate writes its
//!   own loop over the two generic functions; only the waiting differs.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Generic over
//! `erly-node-substrate` (layer 6); depends on `erly-node-blocking` (layer 7)
//! only for the concrete `run_drive_loop`. See
//! `docs/crates/erly-genserver-blocking.md` for full scope.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod callback;
mod drive;
mod error;

pub use callback::{CallReply, CastReply, GenServer, InfoReply, SysReply};
pub use drive::{
    ApplyResult, Outcome, apply_outcome, dispatch_event, run_drive_loop, spawn_genserver,
};
pub use error::GenServerError;
