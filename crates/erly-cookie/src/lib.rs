//! Erlang authentication-cookie reader.
//!
//! See `docs/crates/erly-cookie.md` for scope, performance budget,
//! test strategy, and the open questions whose resolution will be
//! reflected in the type bodies below.
//!
//! This crate is layer 2 per ADR 0001 (sibling of `erly-etf` and
//! `erly-beam-format`; same-layer DAGs are allowed per ADR 0009).
//! Unlike its siblings it is NOT sans-io: it is the cookie-file
//! reader, which means I/O at the public surface is by design.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod cookie;
mod error;

pub use cookie::{
    Cookie, create_at_path, ensure_default, read_default, read_default_ignore_perms,
    read_from_path, read_from_path_ignore_perms,
};
pub use error::{CookieError, FileKind};
