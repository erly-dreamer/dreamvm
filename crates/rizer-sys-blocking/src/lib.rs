//! Live client for the OTP `sys` query surface.
//!
//! Pairs with the sans-io codec in `rizer-sys` per ADR 0017: the codec owns
//! the wire shapes and decoders; this crate owns the connection-driving
//! client. A tool builder calls [`SysClient::connect`] and gets typed values
//! back without hand-assembling RPC envelopes or per-reply term decoding.
//!
//! See `docs/crates/rizer-sys-blocking.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-blocking` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use rizer_sys_blocking::{SysClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole};
//! use rizer_sys::{LogFlag, StatisticsFlag, name_local};
//! use rizer_symbols::{Atom, NodeName};
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("rizer@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut live = SysClient::connect(&local, &peer, "cookie", &ConnectOptions::default()).unwrap();
//!
//! let name = name_local(Atom::from_utf8(b"code_server").unwrap());
//! let status = live.get_status(name.clone()).unwrap();
//! eprintln!("module={} state={:?}", status.module.as_str(), status.sys_state);
//!
//! let state = live.get_state(name.clone()).unwrap();
//! eprintln!("state={state:?}");
//!
//! live.close();
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::SysClient;
pub use error::SysClientError;
pub use rizer_erldist_blocking::Adapter;

// Re-export the sans-io sibling's public surface so live-client consumers
// do not need a second dep just to name the codec types. Per ADR 0017's
// API-stability commitment.
pub use rizer_sys::{
    LogFlag, LogReply, RpcEnvelope, Statistics, StatisticsFlag, StatisticsReply, SysError,
    SysState, SysStatus, TermDescription, encode_get_state_call, encode_get_status_call,
    encode_log_call, encode_resume_call, encode_statistics_call, encode_suspend_call, name_local,
    name_pid, parse_get_state_reply, parse_get_status_reply, parse_log_reply, parse_resume_reply,
    parse_statistics_reply, parse_suspend_reply,
};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_blocking::ConnectOptions;
