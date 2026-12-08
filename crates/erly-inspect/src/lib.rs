//! Build a Rust client that asks a running Erlang node about its processes,
//! loaded code, and applications. The client can work with an ordinary OTP
//! node without embedding a BEAM VM of its own.
//!
//! A remote procedure call names an Erlang module, function, and list of
//! arguments. With the default features you can build the request and decode
//! its reply without connecting. For example, ask how the peer loads code.
//!
//! ```rust
//! use erly_inspect::RpcCall;
//! use erly_inspect::code::{Atom, CodeMode, Term, calls::GetMode};
//!
//! let call = GetMode.encode();
//! assert_eq!(call.module.as_str(), "code");
//! assert_eq!(call.function.as_str(), "get_mode");
//! assert!(call.args.is_empty());
//!
//! let reply = Term::Atom(Atom::known("interactive"));
//! assert_eq!(GetMode::decode(reply).unwrap(), CodeMode::Interactive);
//! ```
//!
//! The request names `code:get_mode/0`, where `/0` means it takes no arguments.
//! An interactive node loads modules on demand, and the reply decoder gives
//! the caller a Rust enum for that mode.
//!
//! ## Choose a query or a live session
//!
//! - [`RpcCall`] describes a request and its reply type. [`code`] queries and
//!   manages loaded modules, while [`code_server_model`] models load and purge
//!   operations locally.
//! - Follow a running application with [`app_runtime`], [`supervisor`],
//!   [`process_info`], and [`sys`]. Inspect the host with [`system_info`] and
//!   [`port_info`], or access files and shared terms with [`mod@file`] and
//!   [`persistent_term`].
//! - For connected nodes, [`net_kernel`] covers distribution, [`global`]
//!   covers registered names and locks, and [`pg`] covers process groups.
//!   [`tracer_client`] reads a stream from a trace port.
//! - The `blocking` and `tokio` features add live clients and `trace`, `cprof`,
//!   `eprof`, `fprof`, `msacc`, and `instrument` sessions.
//! - Enable `cluster` for multi-node queries or `anchor` for peer-side cleanup
//!   on disconnect. The `cover` feature includes both and a blocking client for
//!   collecting coverage.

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
