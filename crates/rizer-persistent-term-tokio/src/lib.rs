//! Async tokio client for the OTP `persistent_term` query surface.
//!
//! The async counterpart of `rizer-persistent-term-blocking`. Wraps the same
//! sans-io codec (`rizer-persistent-term`) via `AsyncClient` from
//! `rizer-rpc-tokio`. A tool builder calls [`PersistentTermTokioClient::connect`]
//! and gets typed values back without hand-assembling RPC envelopes or
//! per-reply term decoding.
//!
//! See `docs/crates/rizer-persistent-term-tokio.md` for full scope,
//! behavioural guarantees, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-tokio` (also layer 5) per ADR 0009.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod client;
pub mod error;

pub use client::PersistentTermTokioClient;
pub use error::PersistentTermTokioClientError;

// Re-export the sans-io sibling's public surface so tokio-client consumers
// do not need a second dep just to name the codec types. Per ADR 0017's
// API-stability commitment.
pub use rizer_persistent_term::{
    PersistentTermError, PersistentTermInfo, RpcEnvelope, TermDescription, encode_get_all_call,
    encode_get_call, encode_get_default_call, encode_info_call, parse_get_all_reply,
    parse_get_default_reply, parse_get_reply, parse_info_reply,
};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{AsyncAdapter, DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_tokio::ConnectOptions;
