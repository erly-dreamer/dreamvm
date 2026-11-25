//! Read-only live BEAM node and cluster inspection codecs, remote
//! trace/profiler sessions, and nanny-lease anchors.
//!
//! All pure sans-I/O codecs and the [`rpc_call::RpcCall`] trait are available
//! with default features (`default = []`). Opt into runtime transports and
//! session workflows via additive features:
//!
//! - `blocking` - synchronous clients and trace/profiler sessions over
//!   `erly-dist`.
//! - `tokio` - async Tokio clients and trace/profiler sessions over
//!   `erly-dist`.
//! - `anchor` - peer-side cleanup-on-disconnect nanny leases.
//! - `cluster` - multi-node cluster introspection and fleet fan-out.
//! - `cover` - remote BEAM coverage sessions (implies `anchor`, `cluster`, `blocking`).

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]

mod deps;
pub mod rpc_call;

pub mod app_runtime;
pub mod code;
pub mod code_server_model;
pub mod file;
pub mod global;
pub mod net_kernel;
pub mod persistent_term;
pub mod pg;
pub mod port_info;
pub mod process_info;
pub mod supervisor;
pub mod sys;
pub mod system_info;
pub mod tracer_client;

#[cfg(feature = "anchor")]
pub mod anchor;
#[cfg(feature = "cluster")]
pub mod cluster;
#[cfg(feature = "cover")]
pub mod cover;
#[cfg(any(feature = "blocking", feature = "tokio"))]
pub mod cprof;
#[cfg(any(feature = "blocking", feature = "tokio"))]
pub mod eprof;
#[cfg(any(feature = "blocking", feature = "tokio"))]
pub mod fprof;
#[cfg(any(feature = "blocking", feature = "tokio"))]
pub mod instrument;
#[cfg(any(feature = "blocking", feature = "tokio"))]
pub mod msacc;
#[cfg(any(feature = "blocking", feature = "tokio"))]
pub mod trace;

pub use rpc_call::{RpcCall, RpcEnvelope};
