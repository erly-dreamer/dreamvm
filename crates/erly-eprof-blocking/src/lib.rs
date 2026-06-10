//! Typed live wrapper over OTP's call-time profiling API.
//!
//! A tool builder calls [`EprofClient::sample`] to run a controlled
//! measurement window -- start the gen_server, log to file,
//! start_profiling, sleep remotely, stop_profiling, analyze, read
//! the file, parse -- and get back an [`EprofAnalysis`] value; or
//! uses the fine-grained [`EprofClient::start`] /
//! [`EprofClient::start_profiling`] / [`EprofClient::stop_profiling`] /
//! [`EprofClient::analyze`] / [`EprofClient::stop`] controls for longer
//! profiling passes.
//!
//! See `docs/crates/erly-eprof-blocking.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `erly-erldist-blocking` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//! use erly_eprof_blocking::{
//!     ConnectOptions, EprofClient, EprofPattern, EprofScope, DFlags, HandshakeIdentity,
//!     HandshakeRole,
//! };
//! use erly_symbols::{Atom, NodeName};
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut live = EprofClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default()
//! ).unwrap();
//!
//! // Sample: start gen_server, log to file, start_profiling rex with a
//! // module-restricted pattern, sleep 200ms, stop_profiling, analyze.
//! let rex = Atom::from_utf8(b"rex").unwrap();
//! let analysis = live.sample(
//!     &EprofScope::Named(vec![rex.clone()]),
//!     &EprofPattern::module(rex),
//!     Duration::from_millis(200),
//! ).unwrap();
//! let (total_calls, total_us) = analysis.totals();
//! println!("total calls: {total_calls}, total time: {total_us}us");
//!
//! // Fine-grained: start gen_server, log, start_profiling, let user
//! // do work, stop_profiling, analyze, stop gen_server.
//! live.start().unwrap();
//! live.log().unwrap();
//! let names = vec![Atom::from_utf8(b"my_server").unwrap()];
//! let my_mod = Atom::from_utf8(b"my_module").unwrap();
//! live.start_profiling(&EprofScope::Named(names), &EprofPattern::module(my_mod)).unwrap();
//! // ... trigger work on remote ...
//! live.stop_profiling().unwrap();
//! let analysis2 = live.analyze().unwrap();
//! live.stop().unwrap();
//! println!("processes: {}", analysis2.processes().len());
//!
//! live.close();
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;
mod scope;
mod wire;

pub use client::{ANALYZE_RPC_TIMEOUT, EprofClient};
pub use erly_erldist_blocking::Adapter;
pub use error::EprofClientError;
pub use scope::{EprofPattern, EprofScope, PatternArity, PatternPart};

// Re-export erly-eprof public types so consumers get the full typed
// output without needing a direct dep on erly-eprof.
pub use erly_eprof::{
    EprofAnalysis, EprofError, EprofMfa, EprofMode, EprofPid, EprofProcess, EprofRow, EprofTotalRow,
};

// Re-export upstream dist / connection types consumers compose with.
pub use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_blocking::ConnectOptions;

/// Internal encoding helpers and probe seams, exposed for tests only.
///
/// Production consumers should not depend on this module: shape and
/// signatures may change without notice.
#[doc(hidden)]
pub mod _internals {
    pub use crate::client::{duration_to_ms, sample_sleep_timeout};
    pub use crate::wire::{
        RpcEnvelope, encode_analyze_call, encode_analyze_procs_call, encode_delete_file_call,
        encode_eprof_start_call, encode_eprof_stop_call, encode_erlang_processes_call,
        encode_log_call, encode_sleep_call, encode_start_profiling_call,
        encode_start_profiling_pids_call, encode_stop_profiling_call,
    };
    pub use erly_rpc_blocking::DEFAULT_RPC_TIMEOUT;
    // file:read_file/1 encoder now lives in erly-file; re-exported here so
    // wire_encoding tests continue to reach it via _internals without
    // knowing which crate owns it.
    pub use erly_file::encode_read_file_call;
}
