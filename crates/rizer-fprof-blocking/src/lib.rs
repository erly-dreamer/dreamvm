//! Typed live wrapper over OTP's fprof trace lifecycle.
//!
//! A tool builder calls [`FprofClient::sample`] to run a controlled
//! trace window -- start tracing, sleep remotely, stop tracing, profile
//! the trace file -- in one call; or uses the fine-grained
//! [`FprofClient::trace_start`] / [`FprofClient::trace_stop`] /
//! [`FprofClient::profile_file`] controls for multi-step profiling passes.
//!
//! The trace file is written to the **remote node's filesystem**.
//! File retrieval is out-of-domain: use NFS, scp, or a future
//! `rizer-file-transfer-trigger` to retrieve it. Once retrieved,
//! pass the local path to [`rizer_fprof::open`] or
//! [`rizer_fprof::parse`] to decode the event stream.
//!
//! See `docs/crates/rizer-fprof-blocking.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-blocking` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//! use rizer_fprof_blocking::{
//!     ConnectOptions, DFlags, FprofClient, FprofProcs, HandshakeIdentity, HandshakeRole,
//! };
//! use rizer_symbols::NodeName;
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("rizer@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut live = FprofClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default()
//! ).unwrap();
//!
//! // Sample: trace all processes for 200ms, then profile the trace file.
//! // The trace file is written to "myapp.trace" on the remote node.
//! live.sample("myapp.trace", &FprofProcs::All, Duration::from_millis(200)).unwrap();
//!
//! // Retrieve "myapp.trace" from the remote node (operator concern)
//! // then decode locally:
//! //   let profile = rizer_fprof::open("myapp.trace").unwrap();
//! //   for event in profile.events() { ... }
//!
//! // Fine-grained: start trace, run workload, stop, profile.
//! live.trace_start("myapp2.trace", &FprofProcs::All).unwrap();
//! // ... trigger work on remote ...
//! live.trace_stop().unwrap();
//! live.profile_file("myapp2.trace").unwrap();
//!
//! live.close();
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;
mod procs;
mod wire;

pub use client::FprofClient;
pub use error::FprofClientError;
pub use procs::FprofProcs;
pub use rizer_erldist_blocking::Adapter;

// Re-export rizer-fprof public types so consumers get the full typed
// output without needing a direct dep on rizer-fprof.
pub use rizer_fprof::{FprofError, FprofEvent, FprofMfa, FprofMfaArgs, FprofProfile, GcKind};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_blocking::ConnectOptions;

/// Internal encoding helpers and probe seams, exposed for tests only.
///
/// Production consumers should not depend on this module: shape and
/// signatures may change without notice.
#[doc(hidden)]
pub mod _internals {
    pub use crate::client::{
        DEFAULT_RPC_TIMEOUT, DEFAULT_TRACE_FILE, bootstrap_default_gleader, duration_to_ms,
        sample_sleep_timeout,
    };
    pub use crate::procs::FprofProcs;
    pub use crate::wire::{
        RpcEnvelope, encode_profile0_call, encode_profile1_call, encode_sleep_call,
        encode_trace_start_call, encode_trace_stop_call,
    };
}
