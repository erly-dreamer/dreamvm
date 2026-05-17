//! Typed live wrapper over OTP's call-count profiling API.
//!
//! A tool builder calls [`CprofLive::sample`] to run a controlled
//! measurement window -- start breakpoints, sleep remotely, analyse,
//! stop -- and get back a [`CprofAnalysis`] value; or uses the
//! fine-grained [`CprofLive::start`] / [`CprofLive::analyse`] /
//! [`CprofLive::stop`] / [`CprofLive::restart`] controls for longer
//! profiling passes.
//!
//! See `docs/crates/rizer-cprof-live.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-blocking` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//! use rizer_cprof_live::{
//!     ConnectOptions, CprofLive, CprofScope, DFlags, HandshakeIdentity,
//!     HandshakeRole,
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
//! let mut live = CprofLive::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default()
//! ).unwrap();
//!
//! // Sample: start, sleep 200ms on remote, analyse, stop.
//! let analysis = live.sample(
//!     &CprofScope::All,
//!     Duration::from_millis(200),
//! ).unwrap();
//! println!("total calls: {}", analysis.total_call_count());
//!
//! // Fine-grained: start, let user do work, analyse, stop.
//! let my_mod = Atom::from_utf8(b"my_module").unwrap();
//! live.start(&CprofScope::Module(my_mod.clone())).unwrap();
//! // ... trigger work on remote ...
//! let analysis2 = live.analyse_module(&my_mod, 1).unwrap();
//! live.stop().unwrap();
//! println!("total calls: {}", analysis2.total_call_count());
//!
//! live.close();
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;
mod scope;
mod wire;

pub use client::CprofLive;
pub use error::CprofLiveError;
pub use rizer_erldist_blocking::Adapter;
pub use scope::CprofScope;
pub use wire::WireEncodeError;

// Re-export rizer-cprof public types so consumers get the full typed
// output without needing a direct dep on rizer-cprof.
pub use rizer_cprof::{CprofAnalysis, CprofError, CprofFunction, CprofMfa, CprofModule};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_blocking::ConnectOptions;

/// Internal encoding helpers and probe seams, exposed for tests only.
///
/// Production consumers should not depend on this module: shape and
/// signatures may change without notice.
#[doc(hidden)]
pub mod _internals {
    pub use crate::client::{DEFAULT_RPC_TIMEOUT, duration_to_ms, sample_sleep_timeout};
    pub use crate::wire::{
        RpcEnvelope, encode_analyse0_call, encode_analyse1_call, encode_analyse2_call,
        encode_restart_call, encode_sleep_call, encode_start_call, encode_stop_call,
    };
}
