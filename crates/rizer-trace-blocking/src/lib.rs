//! Safe, recipe-driven blocking tracer for BEAM nodes.
//!
//! Wraps the OTP `dbg` API with redbug-style safety guardrails so a
//! tool builder can say "trace these MFA patterns on these processes
//! for this long, emit events to me, then stop and clean up" without
//! hand-assembling RPC calls, running a TCP listener, managing a
//! tracer process, and remembering to `dbg:stop_clear()` on every
//! exit path.
//!
//! See `docs/crates/rizer-trace-blocking.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-blocking` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//! use rizer_trace_blocking::{
//!     ConnectOptions, HandshakeIdentity, HandshakeRole, Recipe, TraceClient,
//!     Pattern, PatternAction, PatternScope, ProcessSelector, ProcessFlags,
//!     Limits, DFlags,
//! };
//! use rizer_symbols::{Atom, NodeName};
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("rizer@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut trace_client = TraceClient::connect(&local, &peer, "cookie", &ConnectOptions::default())
//!     .unwrap();
//!
//! let recipe = Recipe {
//!     patterns: vec![Pattern::Mfa {
//!         module: Atom::from_utf8(b"lists").unwrap(),
//!         function: Atom::from_utf8(b"seq").unwrap(),
//!         arity: 2,
//!         action: PatternAction::ReturnTrace,
//!         scope: PatternScope::Exported,
//!     }],
//!     processes: ProcessSelector::All,
//!     flags: ProcessFlags::default(),
//!     limits: Limits {
//!         max_events: Some(10),
//!         max_duration: Some(Duration::from_secs(30)),
//!         read_timeout: Some(Duration::from_secs(5)),
//!     },
//! };
//!
//! let session = trace_client.trace(&recipe).unwrap();
//! for event in session {
//!     println!("{:?}", event.unwrap());
//! }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod limits;
mod recipe;
mod session;

pub use error::TraceClientError;
pub use recipe::{
    Limits, Pattern, PatternAction, PatternScope, ProcessFlags, ProcessSelector, Recipe,
};
pub use rizer_erldist_blocking::Adapter;
pub use session::{StopReason, TraceClient, TraceSession, TraceSummary};

/// Internal recipe-encoding helpers, exposed for tests only.
///
/// Production consumers should not depend on this module: shape and
/// signatures may change without notice. The integration tests under
/// `tests/recipe_encoding.rs` exercise the encoders here.
#[doc(hidden)]
pub mod _recipe_internals {
    pub use crate::recipe::{
        RpcEnvelope, encode_receive_match_spec_call, encode_recipe_envelopes,
        encode_stop_clear_call, encode_trace_port_control_call, encode_trace_port_spec_call,
        encode_tracer_call,
    };
}

// Re-export upstream types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_blocking::ConnectOptions;
pub use rizer_trace_events::TraceEvent;
