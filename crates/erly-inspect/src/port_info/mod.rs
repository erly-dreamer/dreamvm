//! Typed request and reply shapes for the OTP `erlang:ports/0`,
//! `erlang:port_info/1`, and `erlang:port_info/2` BIFs.
//!
//! Encodes the BIF calls as Erlang terms and decodes the typed
//! replies. Pure functions over [`erly_etf::Term`]; no I/O, no
//! connection management. If you want to inspect live ports from
//! Rust, use `erly_port_info_blocking` or `erly_port_info_tokio`,
//! which drive this codec over a dist connection.
//!
//! ## Quick start
//!
//! ```
//! use erly_inspect::port_info::{Item, encode_ports_call};
//! use erly_symbols::Atom;
//!
//! let call = encode_ports_call();
//! // `call` is an `RpcEnvelope` with module=erlang, function=ports.
//! // Hand it to your RPC driver; feed the reply back through
//! // `parse_ports_reply`.
//! assert_eq!(call.module, Atom::known("erlang"));
//! assert_eq!(call.function, Atom::known("ports"));
//!
//! let item = Item::Connected;
//! assert_eq!(item.as_str(), "connected");
//! ```
//!
//! ## Background
//!
//! A port in Erlang is a handle to an external channel: a driver
//! instance, an opened file, or a spawned OS process. The VM tracks
//! every live port and exposes its metadata through the `port_info`
//! BIFs. `ports()` lists every live port identifier on the node;
//! `port_info(Port)` returns the full property list for one port;
//! `port_info(Port, Item)` queries a single key.
//!
//! If you are coming from Rust and have not worked with OTP: a port is
//! roughly the BEAM's analogue of a file descriptor that also covers
//! spawned subprocesses and driver instances.
//!
//! **Sans-io** means these are pure encode/decode functions. You call
//! `encode_*` to build the wire term, send it through whatever
//! transport you use, and pass the reply term to `parse_*` for a typed
//! result. The codec does not own a socket or a runtime.
//!
//! ## Main entry points
//!
//! **Encoding** (build call terms):
//! - [`encode_ports_call`], [`encode_port_info_call_all`],
//!   [`encode_port_info_call_item`].
//! - [`Item`] enumerates the single-key query atoms accepted by
//!   `port_info/2`.
//!
//! **Decoding** (parse reply terms):
//! - [`parse_ports_reply`], [`parse_port_info_reply`],
//!   [`parse_port_info_item_reply`].
//!
//! **Types**: [`PortInfo`] (the proplist for `port_info/1`),
//! [`PortInfoItem`] (a single key's value from `port_info/2`),
//! [`Locking`].
//!
//! **Errors**: [`PortInfoError`] carries typed failures including
//! `BadRpc` (the peer's RPC layer returned an error),
//! `UnexpectedReply` (the reply did not match the expected shape), and
//! `WrongValueType` for a value that did not match its key. `BadRpc`
//! retains the peer's reason term verbatim without rebuilding its
//! nested storage.
//!
//! ## Related crates
//!
//! - `erly-port-info-blocking` - blocking client that owns the dist
//!   connection and drives this codec. Start here if you want to
//!   inspect live ports.
//! - `erly-port-info-tokio` - async tokio sibling.
//!
//! ## Runtime stance
//!
//! Sans-io. Pure functions over [`erly_etf::Term`]. No I/O, no
//! connection management, no threads, no logging.
mod decoding;
mod encoding;
mod error;
mod item;
mod types;

pub use decoding::{parse_port_info_item_reply, parse_port_info_reply, parse_ports_reply};
pub use encoding::{
    RpcEnvelope, encode_port_info_call_all, encode_port_info_call_item, encode_ports_call,
};
pub use error::{PortInfoError, TermDescription};
pub use item::Item;
pub use types::{Locking, PortInfo, PortInfoItem};

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;
pub use erly_symbols::{Atom, Pid, Port};

#[cfg(feature = "blocking")]
pub mod blocking;
pub mod calls;
#[cfg(feature = "tokio")]
pub mod tokio;
