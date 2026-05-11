//! Read-only parser for OTP DETS v9 on-disk files.
//!
//! Reference: `~/github/erlang/otp/lib/stdlib/src/dets_v9.erl` and
//! `dets.hrl`. Public surface declared in
//! `docs/crates/rizer-dets.md`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod error;
mod file;
mod header;
mod iter;
mod probe;

pub use error::DetsError;
pub use file::{DetsFile, DetsObject, parse, parse_permissive};
pub use header::{ClosedStatus, DetsHeader, HashMethod, TableType};
pub use probe::probe;
