//! Tokio async adapter for `erly-epmd`.
//!
//! Drives the sans-io EPMD state machine over `tokio::net::TcpStream` for each
//! of the four EPMD transactions: lookup, names, kill, and register.
//!
//! Sibling of `erly-epmd-blocking`. Both implement the same EPMD wire
//! protocol; they differ only in the I/O driver. This crate uses tokio;
//! the blocking sibling uses `std::net`.
//!
//! No blocking I/O, no `std::net` socket types.
//!
//! See `docs/crates/erly-epmd-tokio.md` for full scope and lifecycle
//! contracts. Reference: `lib/kernel/src/erl_epmd.erl`.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::{EpmdClient, EpmdRegistration};
pub use error::{CloseStage, EpmdTokioError, TimeoutStage};

// Re-export wire types so consumers do not need a direct erly-epmd dep.
pub use erly_epmd::{
    KillResponse, NamesEntry, NamesResponse, NodeRegistration, NodeType, OUR_DIST_HIGH,
    OUR_DIST_LOW, PortResponse, Protocol, RegisterRequest, RegisterResponse, best_version,
};
