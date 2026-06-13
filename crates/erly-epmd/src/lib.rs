//! Erlang Port Mapper Daemon (EPMD) sans-io client.
//!
//! Encodes the four EPMD request types into byte buffers and decodes
//! EPMD replies into typed values. Owns no sockets, no timers, no
//! runtime. The synchronous adapter (`erly-epmd-blocking`, phase 4)
//! is what drives the wire.
//!
//! See `docs/crates/erly-epmd.md` for full scope, performance budget,
//! test strategy, wire-format references, and open questions.
//!
//! Layer 3 per ADR 0001 / 0009; sans-io per ADR 0002.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod decode;
mod encode;
mod error;
mod negotiate;
pub mod tags;
mod types;

pub use decode::{
    decode_kill_response, decode_names_response, decode_port_response, decode_register_response,
};
pub use encode::{encode_kill, encode_names, encode_port_please, encode_register};
pub use error::{EpmdError, NameLimitKind};
pub use negotiate::{OUR_DIST_HIGH, OUR_DIST_LOW, best_version};
pub use types::{
    KillResponse, NamesEntry, NamesResponse, NodeRegistration, NodeType, PortResponse, Protocol,
    RegisterRequest, RegisterResponse,
};
