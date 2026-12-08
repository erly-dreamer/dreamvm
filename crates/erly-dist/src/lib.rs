//! Exchange messages with Erlang or Elixir nodes from Rust. A node is a named
//! participant in an Erlang cluster. [`Handshake`] introduces two nodes and
//! authenticates them with their shared secret (the Erlang cookie). Once they're
//! connected, [`Connection`] translates between Rust messages and wire bytes.
//!
//! # Quick start
//!
//! ```toml
//! [dependencies]
//! erly-dist = "0.1"
//! ```
//!
//! Build the first packet of a TCP distribution handshake and read the name
//! that the peer will see.
//!
//! ```rust
//! use erly_dist::{DFlags, Framing, Handshake, HandshakeIdentity, HandshakeRole, NodeName};
//! use erly_dist::send_name_peer;
//!
//! let name = NodeName::parse("orders@localhost").unwrap();
//! let peer = NodeName::parse("billing@localhost").unwrap();
//! let local = HandshakeIdentity::new(name.clone(), 1, HandshakeRole::Initiator, DFlags::default());
//! let framing = Framing::Packet2;
//! let (_handshake, packet) = Handshake::initiate(local, peer, "example-cookie", 0, framing);
//!
//! let body = &packet[framing.prefix_len()..];
//! assert_eq!(send_name_peer(body), Some(name));
//! ```
//!
//! The packet introduces `orders@localhost`, including a length prefix so your
//! transport can write it as-is. The returned handshake keeps the state needed
//! to authenticate the peer as replies arrive.
//!
//! # Driving a connection
//!
//! Feed incoming bytes to [`Handshake::feed_bytes`] and write outgoing
//! [`HandshakeEvent::WriteBytes`] to your transport. On
//! [`HandshakeEvent::HandshakeComplete`], call
//! [`Handshake::into_connection_with_remainder`]. Pass any remaining bytes to
//! [`Connection::feed_bytes`] first because the final handshake packet and
//! the first message can arrive in the same read.
//!
//! Use [`Connection::send`] to encode a [`DistMessage`] and handle [`DistEvent`]
//! values when you feed bytes back in. The [`rpc`] module builds remote
//! function calls on top of an established connection.
//!
//! # Feature flags
//!
//! The default codec leaves transport and timing to you.
//!
//! - `blocking` and `tokio` provide TCP adapters. Add `tls` to either adapter
//!   for encrypted connections. `quic` includes `tokio` and `tls` for QUIC peers.
//! - `pool` adds connection pool configuration and, with a transport adapter,
//!   clients that manage multiple peers.
//! - `test-helpers` exposes helpers for simulating transport failures.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
mod async_adapter;
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
mod atom_cache;
#[cfg(any(feature = "blocking", all(feature = "tokio", feature = "tls")))]
#[doc(hidden)]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod check_ip;
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
mod connection;
mod dflags;
mod error;
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
mod handshake;
mod identity;
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod inet_opts;
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
mod message;
mod observer;
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
mod prepared;
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod rpc;

#[cfg(feature = "blocking")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod blocking;
#[cfg(feature = "pool")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod pool;
#[cfg(feature = "tokio")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod tokio;

// The term and identity vocabulary this crate's own surface hands back:
// `DistMessage::Send.message` is a `Term`, `DistError::EtfDecode`
// sources a `DecodeError`, several error variants carry a
// `TermDescription`, `Handshake::initiate` takes a `NodeName`, and the
// spawn / alias messages carry `Atom`s, `Pid`s and `Ref`s.
// `MonitorTarget` is already re-exported from `message` per ADR 0004.
pub use erly_etf::{DecodeError, Term, TermDescription};
pub use erly_symbols::{Atom, NodeName, Pid, Ref};

pub use async_adapter::{AsyncAdapter, EnqueueError, LocalAsyncAdapter};
pub use atom_cache::{AtomCache, AtomCacheError, AtomCacheStats, SeenBitset};
pub use connection::{Adapter, AdapterWaker, Connection, DistEvent, FRAGMENT_SIZE, NodeDownReason};
pub use dflags::{DFlag, DFlags};
#[doc(hidden)]
pub use erly_etf::EncodedEtfChunk;
pub use error::{AuthStage, CloseReason, CookieResolverError, DistError, IdentityKind};
pub use handshake::{
    AcceptCookieFuture, AcceptCookieResolver, DFLAG_DIST_MANDATORY, Framing, Handshake,
    HandshakeEvent, HandshakeState, MAX_HANDSHAKE_FRAME_LEN, NAMED_MANDATORY_FLAGS,
    expand_mandatory_25_flag, gen_challenge, send_name_peer,
};
pub use identity::{HandshakeIdentity, HandshakeRole, PeerInfo};
pub use message::{
    AltactTarget, DistMessage, MonitorTarget, SpawnOptList, SpawnOption, SpawnReplyFlags,
    SpawnResult,
};
pub use observer::TrafficObserver;
#[doc(hidden)]
pub use prepared::{
    PreencodedEtfSegmentsRejection, PreencodedEtfTerm, PreencodedEtfTermRejection,
    PreencodedEtfTermRejectionKind, PreparedDistFrame, PreparedDistFrameChunks, PreparedDistSend,
    PreparedDistSendFailure, PreparedDistSendFailureKind, PreparedDistSendTarget,
    PreparedDistSpawnReply, PreparedDistSpawnReplyFailure, PreparedDistSpawnReplyFailureKind,
    PreparedDistSpawnRequest, PreparedDistSpawnRequestFailure, PreparedDistSpawnRequestFailureKind,
    PreparedFrameAdmissionFailure, PreparedFrameAdmissionFailureKind, PreparedFrameCommitFailure,
    WrappedPreencodedEtfSegmentsRejection, WrappedPreencodedEtfTermRejection,
    prepared_dist_send_term_budget, prepared_dist_spawn_request_term_budget,
};
