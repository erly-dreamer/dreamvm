//! Sans-io state machine for the Erlang distribution protocol.
//!
//! Drives the two phases of Erlang node-to-node communication: a
//! [`Handshake`] that negotiates identity, flags, and a shared secret,
//! and a [`Connection`] that parses the post-handshake message stream
//! and encodes outbound messages.
//!
//! ## Quick start
//!
//! The codec is driven in a pull-based loop. Feed bytes in; get events
//! out. Send by handing a [`DistMessage`] to [`Connection::send`] and
//! writing the returned bytes to your transport.
//!
//! ```no_run
//! use erly_dist::{
//!     DFlags, Framing, Handshake, HandshakeEvent, HandshakeIdentity,
//!     HandshakeRole, NodeName,
//! };
//! use std::io::{Read, Write};
//! use std::net::TcpStream;
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//!
//! // `initiate` returns the machine and the first bytes to write.
//! // The port is the peer's distribution port, which EPMD reports for
//! // the peer's name; 127.0.0.1:5672 here stands in for that address.
//! let (mut hs, initial_out) =
//!     Handshake::initiate(local, peer, "cookie", 1, Framing::Packet2);
//!
//! let mut stream = TcpStream::connect("127.0.0.1:5672").unwrap();
//! stream.write_all(&initial_out).unwrap();
//!
//! // Drive the handshake: read a chunk, feed it in, and answer every
//! // `WriteBytes` event, until the handshake completes or the peer goes
//! // away. Only `HandshakeComplete` means the machine is ready to
//! // convert -- never call `into_connection_with_remainder` before it.
//! let (mut conn, remainder) = loop {
//!     let mut chunk = [0u8; 4096];
//!     let n = stream.read(&mut chunk).unwrap();
//!     if n == 0 {
//!         panic!("peer closed the connection mid-handshake");
//!     }
//!     let mut complete = false;
//!     for event in hs.feed_bytes(&chunk[..n]) {
//!         match event {
//!             HandshakeEvent::WriteBytes(out) => {
//!                 stream.write_all(&out).unwrap();
//!             }
//!             HandshakeEvent::HandshakeComplete { .. } => complete = true,
//!             HandshakeEvent::Closed { reason } => {
//!                 panic!("handshake closed: {reason:?}")
//!             }
//!             _ => {} // diagnostics, pauses the adapter resolves, ...
//!         }
//!     }
//!     if complete {
//!         break hs
//!             .into_connection_with_remainder()
//!             .expect("complete handshake converts");
//!     }
//! };
//!
//! // The peer may have pipelined the first post-handshake message into
//! // the same read as the final handshake frame; those bytes arrive here
//! // as `remainder`. Feed them to the connection before entering the
//! // steady-state read loop so nothing is lost.
//! conn.feed_bytes(&remainder);
//!
//! // Steady state is the same pull-based loop with `Connection`:
//! // `conn.feed_bytes(&chunk[..n])` yields `DistEvent`s per inbound
//! // frame, and `conn.send(message)` returns framed bytes to write.
//! ```
//!
//! ## Background
//!
//! The Erlang distribution protocol (called "dist") lets two Erlang
//! nodes exchange messages over a TCP connection. Each node has a name
//! (`name@host`), a cookie (shared secret for authentication), and a
//! set of distribution flags negotiated during the handshake.
//!
//! If you are coming from Rust and have not worked with BEAM
//! distribution: the protocol has two phases. The handshake
//! authenticates both nodes via a challenge-response keyed by the
//! cookie and negotiates capabilities (which message formats, atom
//! caching, fragmentation). After the handshake, both sides exchange
//! messages encoded as Erlang external term format. [`Connection::send`]
//! frames each message with a distribution header carrying atom-cache
//! references when the atom cache (`DFLAG_DIST_HDR_ATOM_CACHE`) is
//! negotiated, and with the plain pass-through framing otherwise; with
//! fragments also negotiated, a large atom-cache message becomes a
//! fragment header frame followed by continuation frames as needed.
//! Inbound, [`Connection::feed_bytes`] decodes each of these shapes,
//! reassembling fragments when they were negotiated.
//!
//! Outbound encoding does not consume Rust call stack in proportion to
//! [`Term`] nesting depth. [`Connection::send`] uses explicit
//! continuation frames for capability checks, atom-cache collection and
//! substitution, and the pass-through ETF encoder. Auxiliary traversal state
//! grows with nesting depth rather than sibling count, and flat compounds use
//! direct loops. The optional traffic-observer copy is stack-safe as well.
//! Output bytes still grow with the message, and observer implementations
//! remain responsible for their own behavior.
//!
//! **Sans-io** means this crate does not own a socket or a runtime.
//! You call [`Handshake::feed_bytes`] / [`Connection::feed_bytes`] when
//! bytes arrive from your transport, and you write the bytes returned
//! by [`Connection::send`] to that transport yourself. The benefit is
//! runtime neutrality: the same codec works under blocking I/O, tokio,
//! or any custom transport.
//!
//! If you do not need direct protocol control, enable the `blocking`
//! (`erly_dist::blocking`) or `tokio` (`erly_dist::tokio`) feature, which own
//! the transport and drive the codec for you.
//!
//! ## Main types
//!
//! - [`Handshake`] - the handshake driver. Produces [`HandshakeEvent`]s
//!   and outgoing bytes. Transitions into a [`Connection`] via
//!   [`Handshake::into_connection`].
//! - [`Connection`] - the post-handshake driver. Parses inbound
//!   [`DistEvent`]s and encodes outbound [`DistMessage`]s.
//! - [`DistMessage`] - outbound message type (`SEND`, `LINK`,
//!   `MONITOR`, `SPAWN_REQUEST`, ...).
//! - [`DistEvent`] - inbound event type.
//! - [`DFlags`] / [`DFlag`] - the capability flags negotiated during
//!   handshake (atom caching, UTF-8 atoms, fragmentation, etc.).
//! - [`HandshakeIdentity`] / [`HandshakeRole`] - local node name,
//!   creation counter, and whether you are initiating or accepting.
//! - [`Adapter`] / [`AsyncAdapter`] - the transport traits that the
//!   `blocking` and `tokio` modules implement.
//!
//! ## Related modules and crates
//!
//! - `blocking` (`feature = "blocking"`) - blocking dist adapter over TCP.
//! - `tokio` (`feature = "tokio"`) - async dist adapter over tokio TCP.
//! - `blocking::tls` (`features = ["blocking", "tls"]`) /
//!   `tokio::tls` (`features = ["tokio", "tls"]`) - TLS variants.
//! - `erly-etf` - the term format used inside dist messages.
//! - [`rpc`] - higher-level `rpc:call` / `erpc:call` state machine
//!   layered on top of an established dist connection.
//!
//! ## Runtime stance
//!
//! Sans-io: no sockets, no runtime, no threads, no logging. The state
//! machines are `Send + Sync + 'static` value types; the caller owns one
//! machine per connection and may move it between threads.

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
