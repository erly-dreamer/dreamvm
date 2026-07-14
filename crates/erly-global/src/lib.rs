//! Typed request and reply shapes for the OTP `global` name-registration
//! module.
//!
//! Encodes the two query BIFs of OTP's `global` module as Erlang terms
//! and decodes the typed replies. Pure functions over [`erly_etf::Term`];
//! no I/O, no connection management, no `Adapter`. If you want to call a
//! live `global` registry from Rust, use `erly-global-blocking` or
//! `erly-global-tokio` instead, which drive this codec over a dist
//! connection.
//!
//! ## Quick start
//!
//! ```
//! use erly_etf::Term;
//! use erly_global::{encode_registered_names_call, encode_whereis_name_call};
//! use erly_symbols::Atom;
//!
//! // Encode `global:registered_names()` (no arguments).
//! let call = encode_registered_names_call();
//! assert_eq!(call.module, Atom::known("global"));
//! assert_eq!(call.function, Atom::known("registered_names"));
//!
//! // Encode `global:whereis_name(my_service)`.
//! let name = Term::Atom(Atom::known("my_service"));
//! let call = encode_whereis_name_call(name);
//!
//! assert_eq!(call.function, Atom::known("whereis_name"));
//! ```
//!
//! ## Background
//!
//! OTP's `global` module is a cluster-wide name registry: a process
//! registers a name on any node, and any other node in the connected
//! cluster can look up the pid registered under that name. The registry
//! serialises registration across a fully-connected node mesh and
//! guarantees that at most one pid holds a given name cluster-wide at
//! any time.
//!
//! If you are coming from Rust and have not worked with OTP: `global`
//! behaves like a distributed `HashMap<Name, Pid>` with strong
//! cluster-wide uniqueness. The two queries this codec covers:
//!
//! - `registered_names/0` lists every name currently registered
//!   cluster-wide.
//! - `whereis_name/1` returns the pid currently holding a given name,
//!   or the atom `undefined` when no process is registered under it.
//!
//! **Sans-io** means these are pure encode/decode functions. You call
//! `encode_*` to build the wire term, send it through whatever transport
//! you use, and pass the reply term to `parse_*` for a typed result. The
//! codec does not own a socket or a runtime.
//!
//! ## Main entry points
//!
//! **Encoding** (build call terms):
//! - [`encode_registered_names_call`] -- list all globally-registered
//!   names.
//! - [`encode_whereis_name_call`] -- look up the pid for a given name.
//!
//! **Decoding** (parse reply terms):
//! - [`parse_registered_names_reply`] -- decode the name list into
//!   `Vec<Term>`.
//! - [`parse_whereis_name_reply`] -- decode a pid-or-`undefined` reply
//!   into `Option<Pid>`.
//!
//! **Errors**: [`GlobalError`] carries typed failures: `BadRpc` (the
//! peer's RPC layer returned a `{badrpc, Reason}` envelope) and
//! `UnexpectedReply` (the reply did not match the expected shape).
//!
//! ## Related crates
//!
//! - `erly-global-blocking` - blocking client that owns the dist
//!   connection and drives this codec. Start here if you want to query a
//!   live `global` registry.
//! - `erly-global-tokio` - async tokio sibling.
//!
//! ## Runtime stance
//!
//! Sans-io. Pure functions over [`erly_etf::Term`]. No I/O, no
//! connection management, no threads, no logging.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod decoding;
mod encoding;
mod error;

pub use decoding::{parse_registered_names_reply, parse_whereis_name_reply};
pub use encoding::{RpcEnvelope, encode_registered_names_call, encode_whereis_name_call};
pub use error::GlobalError;
