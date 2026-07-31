//! Parse and write OTP `ets:tab2file/2,3` snapshot files.
//!
//! An `.ets` file is a `disk_log` halt-log whose items carry ETS table
//! contents: the first item is the table metadata header, subsequent
//! items are the stored objects, and the optional last item (present when
//! `extended_info` is non-empty at write time) is a trailer carrying an
//! object count and/or an MD5 digest of the item payloads.
//!
//! This crate composes [`erly_disk_log::parse_segment`] for outer framing
//! and decodes the ETS-specific item shapes on top. The write path
//! ([`encode_snapshot`], [`write_snapshot`]) is the inverse of the read
//! path ([`parse`], [`open`]): bytes produced by [`encode_snapshot`]
//! round-trip through [`parse`].
//!
//! ## Quick start
//!
//! ```
//! use erly_ets_snapshot::{encode_snapshot, parse, EtsHeader, EtsKind, EtsProtection};
//! use erly_etf::Term;
//! use erly_symbols::Atom;
//!
//! let header = EtsHeader {
//!     name: Atom::known("users"),
//!     kind: EtsKind::Set,
//!     protection: EtsProtection::Public,
//!     named_table: true,
//!     keypos: 1,
//!     size: 2,
//!     major_version: 1,
//!     minor_version: 0,
//!     extended_info: vec![],
//!     extras: vec![],
//! };
//!
//! let objects = vec![
//!     Term::Tuple(vec![Term::Atom(Atom::known("alice")), Term::SmallInteger(1)]),
//!     Term::Tuple(vec![Term::Atom(Atom::known("bob")), Term::SmallInteger(2)]),
//! ];
//!
//! let bytes = encode_snapshot(&header, objects);
//! let snapshot = parse(&bytes).unwrap();
//! assert_eq!(snapshot.header().name.as_str(), "users");
//! assert_eq!(snapshot.objects().len(), 2);
//! ```
//!
//! ## Background
//!
//! Erlang's `ets:tab2file/2` writes an ETS table to disk in a format built
//! on `disk_log`, the append-only log facility that backs `disk_log:log/2`.
//! Each table object is serialized with `term_to_binary/1` (the function
//! that serializes any Erlang value to bytes, roughly serde for the BEAM)
//! and framed as a `disk_log` halt-log entry. `ets:file2tab/1` reads the
//! file back with `binary_to_term/1`.
//!
//! The optional trailer carries an `extended_info` digest: either an object
//! count, an MD5 over the header and object payloads, or both. OTP computes
//! the MD5 over exactly the header item's ETF bytes followed by each
//! object's ETF bytes; the trailer item itself is excluded.
//!
//! ## Main entry points
//!
//! - [`parse`] - decode snapshot bytes into an [`EtsSnapshot`] (sans-io).
//! - [`open`] - read a snapshot from a file path (`std::fs`).
//! - [`encode_snapshot`] / [`write_snapshot`] - serialize a header and
//!   object terms back to `.ets` bytes or a file path.
//! - [`probe`] - cheap four-byte check for the `disk_log` segment magic.
//! - [`EtsSnapshot`] - the parsed result: header, objects, trailer, and
//!   verification methods ([`EtsSnapshot::verify_count`],
//!   [`EtsSnapshot::verify_md5`]).
//! - [`EtsHeader`] - typed table metadata (name, type, protection, keypos,
//!   ...). Unknown header keys are collected in [`EtsHeader::extras`].
//! - [`EtsSnapshotError`] - typed errors for every failure mode.
//!
//! ## Related crates
//!
//! - [`erly_disk_log`] - the `disk_log` halt-log framing layer that wraps
//!   each item's ETF payload.
//! - [`erly_etf`] - external term format encode/decode; each object is a
//!   [`erly_etf::Term`].
//! - [`erly_symbols`] - identity types ([`erly_symbols::Atom`]) carried by
//!   the header.
//!
//! ## Runtime stance and limitations
//!
//! [`parse`] and [`encode_snapshot`] are sans-io: no sockets, no runtime,
//! no threads. [`open`] and [`write_snapshot`] are thin `std::fs` wrappers
//! over the sans-io core.
//!
//! The reader rejects files whose major version is greater than 1 (the
//! only version OTP has shipped since STDLIB 1.5.1) with a typed
//! [`EtsSnapshotError::UnsupportedVersion`]. MD5 verification uses the
//! `md-5` crate.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod parse;
mod probe;
mod types;
mod write;

// The foreign vocabulary this crate hands back: `EtsSnapshot::objects`
// yields `Term`s, `EtsHeader::name` is an `Atom`, and the error enum
// carries the disk-log and ETF failures underneath it.
pub use erly_disk_log::DiskLogError;
pub use erly_etf::{DecodeError, Term};
pub use erly_symbols::Atom;

pub use error::EtsSnapshotError;
pub use probe::probe;
pub use types::{EtsExtendedInfo, EtsHeader, EtsKind, EtsProtection, EtsSnapshot, EtsTrailer};
pub use write::{encode_snapshot, write_snapshot};

use std::path::Path;

/// Open an ETS snapshot from a file path.
///
/// Reads the file, validates the `disk_log` framing, decodes the ETS
/// header, collects the object items, and parses the trailer if present.
///
/// # Errors
///
/// Returns [`EtsSnapshotError`] for any I/O failure, framing error, or
/// malformed ETS item shape.
pub fn open(path: impl AsRef<Path>) -> Result<EtsSnapshot, EtsSnapshotError> {
    let path = path.as_ref().to_path_buf();
    let bytes = std::fs::read(&path).map_err(|source| EtsSnapshotError::Io {
        path: path.clone(),
        source,
    })?;
    let mut snapshot = parse(&bytes)?;
    snapshot.path = Some(path);
    Ok(snapshot)
}

/// Parse ETS snapshot bytes.
///
/// The sans-io entry point: same decode path as [`open`] without the
/// filesystem read. Feed it bytes from any source.
///
/// # Errors
///
/// Returns [`EtsSnapshotError`] for any framing error, missing mandatory
/// header key, unsupported version, or invalid trailer.
pub fn parse(bytes: &[u8]) -> Result<EtsSnapshot, EtsSnapshotError> {
    parse::parse_bytes(bytes)
}
