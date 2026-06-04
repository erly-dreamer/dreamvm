//! Live client for the OTP `supervisor` query surface.
//!
//! Pairs with the sans-io codec in `erly-supervisor` per ADR 0017: the
//! codec owns the wire shapes and decoders; this crate owns the
//! connection-driving client. A tool builder calls
//! [`SupervisorClient::connect`] and gets typed values back without
//! hand-assembling RPC envelopes or per-reply term decoding.
//!
//! See `docs/crates/erly-supervisor-blocking.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `erly-erldist-blocking` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_supervisor_blocking::{SupervisorClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole};
//! use erly_supervisor::sup_local;
//! use erly_symbols::{Atom, NodeName};
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut live = SupervisorClient::connect(&local, &peer, "cookie", &ConnectOptions::default()).unwrap();
//!
//! let sup_ref = sup_local(Atom::from_utf8(b"my_sup").unwrap());
//! let children = live.which_children(sup_ref.clone()).unwrap();
//! for child in &children {
//!     eprintln!("child: {:?}", child.id);
//! }
//!
//! let counts = live.count_children(sup_ref).unwrap();
//! eprintln!("specs={} active={}", counts.specs, counts.active);
//!
//! live.close();
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::SupervisorClient;
pub use erly_erldist_blocking::Adapter;
pub use error::SupervisorClientError;

// Re-export the sans-io sibling's public surface so live-client consumers
// do not need a second dep just to name the codec types. Per ADR 0017's
// API-stability commitment.
pub use erly_supervisor::{
    ChildCounts, ChildInfo, ChildModules, ChildMutationReason, ChildSpec, ChildSpecType,
    ChildState, ChildType, Modules, Restart, RestartChildOk, RpcEnvelope, Shutdown,
    StartChildResult, SupervisorError, TermDescription, encode_count_children_call,
    encode_get_callback_module_call, encode_get_childspec_call, encode_start_child_call,
    encode_start_child_call_typed, encode_which_children_call, parse_count_children_reply,
    parse_get_callback_module_reply, parse_get_childspec_reply, parse_start_child_reply,
    parse_which_children_reply, sup_local, sup_pid,
};

// Re-export upstream dist / connection types consumers compose with.
pub use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_blocking::ConnectOptions;
