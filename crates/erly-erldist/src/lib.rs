//! Erlang distribution protocol sans-io state machine.
//!
//! A two-stage state machine for the Erlang node distribution protocol:
//! a [`Handshake`] driver that owns the `send_name` / `recv_status` /
//! `recv_challenge` / `send_challenge_reply` / `recv_challenge_ack`
//! exchange, and a [`Connection`] driver that takes over once the
//! handshake completes and parses the post-handshake message stream.
//!
//! See `docs/crates/erly-erldist.md` for full scope, performance budget,
//! test strategy, wire-format references, and open questions.
//!
//! Layer 4 per ADR 0001 / 0009; sans-io per ADR 0002.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod async_adapter;
mod atom_cache;
mod connection;
mod dflags;
mod error;
mod handshake;
mod identity;
mod message;
mod observer;

pub use async_adapter::{AsyncAdapter, LocalAsyncAdapter};
pub use atom_cache::{AtomCache, AtomCacheError, AtomCacheStats, SeenBitset};
pub use connection::{Adapter, AdapterWaker, Connection, DistEvent, FRAGMENT_SIZE, NodeDownReason};
pub use dflags::{DFlag, DFlags};
pub use error::{AuthStage, CloseReason, DistError, IdentityKind};
pub use handshake::{
    DFLAG_DIST_MANDATORY, Framing, Handshake, HandshakeEvent, HandshakeState,
    MAX_HANDSHAKE_FRAME_LEN, NAMED_MANDATORY_FLAGS, expand_mandatory_25_flag, gen_challenge,
};
pub use identity::{HandshakeIdentity, HandshakeRole, PeerInfo};
pub use message::{
    AltactTarget, DistMessage, MonitorTarget, SpawnOption, SpawnReplyFlags, SpawnResult,
};
pub use observer::TrafficObserver;
