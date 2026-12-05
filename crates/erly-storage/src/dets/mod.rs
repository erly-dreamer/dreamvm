//! Read OTP DETS v9 on-disk files: the format mnesia uses for its
//! `schema.DAT` and `disc_only_copies` `<tab>.DAT` files.
//! (`disc_copies` tables are `disk_log` files instead: `.DCD`
//! snapshots and `.DCL` redo logs. This module does not parse them;
//! they are read by `crate::disk_log` and, for whole mnesia
//! directories, by `crate::mnesia`'s `parse_dcd` and `parse_dcl`.)
//!
//! The crate takes a byte slice and returns a typed [`DetsFile`]
//! carrying the file header plus a lazy iterator over decoded
//! `(key, object)` pairs. There is no I/O and no runtime: pass the
//! bytes you have (a full read, an mmap, a capture) and walk the
//! objects.
//!
//! ## Quick start
//!
//! ```
//! use erly_storage::dets::{parse, probe};
//!
//! fn put(b: &mut [u8], off: usize, v: u32) {
//!     b[off..off + 4].copy_from_slice(&v.to_be_bytes());
//! }
//!
//! // A synthetic minimal header: a 312-byte header with m = next = 0
//! // (no allocated slots or objects), a zeroed segment-array region,
//! // and a 4-byte trailer. This is a sequential-scan control: strict
//! // parse and iteration accept it, but indexed lookup additionally
//! // needs the real hash geometry (m / next / n) of a file written by
//! // dets:open_file/2 or mnesia.
//! let mut bytes = vec![0u8; 312 + 1024 + 4];
//! put(&mut bytes, 4, 0x00ab_cdef);   // cookie (DETS magic value)
//! put(&mut bytes, 8, 1);             // closed_properly = yes
//! put(&mut bytes, 12, 1);            // type = set
//! put(&mut bytes, 16, 9);            // version = 9
//! put(&mut bytes, 28, 1);            // keypos = 1
//! put(&mut bytes, 48, 1);            // hash_method = phash2
//! // Trailer: file_size - fl_base (fl_base is 0 here, so trailer
//! // equals the file length) sits at the last 4 bytes.
//! let len = bytes.len();
//! put(&mut bytes, len - 4, len as u32);
//!
//! assert!(probe(&bytes));
//! let dets = parse(&bytes).expect("parses");
//! assert_eq!(dets.header().keypos, 1);
//! assert_eq!(dets.objects().count(), 0);
//! ```
//!
//! ## Background
//!
//! DETS is Erlang's on-disk counterpart to ETS, the in-memory term
//! storage. A DETS file is a hash table of Erlang tuples persisted
//! to disk; the OTP-side API is `dets:open_file/2` followed by
//! `dets:traverse/2`. Mnesia stores its schema (`schema.DAT`) and
//! each `disc_only_copies` table (`<tab>.DAT`) as DETS v9 files;
//! this crate reads those unchanged. Its `disc_copies` tables are
//! stored as `disk_log` files instead (`.DCD` snapshots plus `.DCL`
//! redo logs); see `crate::disk_log`.
//!
//! The v9 layout (the only version OTP has emitted since R10B) is
//! a fixed 312-byte header followed by a segment array, slot
//! tables, and object collections. Each stored object is an
//! ETF-encoded tuple; the key is the tuple element at `keypos`
//! (1-indexed).
//!
//! ## Main entry points
//!
//! - [`probe`] - cheap check for the DETS magic cookie at
//!   `bytes[4..8]`. Useful when a tool reads several BEAM on-disk
//!   formats and needs to route bytes to the right parser.
//! - [`parse`] / [`parse_permissive`] - parse the header and
//!   prepare for iteration. Strict rejects files that were not
//!   closed cleanly or whose trailer or MD5 digest is inconsistent;
//!   permissive accepts them so forensic tools can inspect
//!   partially-written files.
//! - [`DetsFile`] - the parsed value. Borrows the byte slice for
//!   the duration of iteration.
//! - [`DetsFile::objects`] - lazy iterator over [`DetsObject`]
//!   pairs in slot order. Object-level decode errors surface as
//!   `Err` items without stopping iteration.
//! - [`DetsFile::lookup`] - indexed point lookup using the OTP v9
//!   hash method and linear-split state recorded in the header.
//!   Hash collisions are filtered with exact term equality.
//! - [`DetsHeader`] - the surfaced header fields (table type,
//!   keypos, slot counts, MD5 digest, ...).
//! - [`DetsError`] - typed errors for each failure mode.
//!
//! ## Related crates
//!
//! - [`erly_etf`] - decodes the ETF-encoded tuples stored inside
//!   each DETS object and adapts those terms to the canonical OTP
//!   portable hash used by indexed lookup. The [`erly_etf::Term`]
//!   values yielded by iteration come from this crate.
//! - `crate::disk_log` (feature-gated) - the sibling format for
//!   mnesia `.DCL` transaction redo logs and `.DCD` snapshots, which
//!   use `disk_log` rather than DETS.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads, no I/O. Random
//! access over large files is served by the caller mmap'ing the
//! file and passing a slice.
//!
//! Read-only. The crate never writes, locks, or modifies a DETS
//! file. Concurrent writers are safe to read alongside as long as
//! the byte slice passed to [`parse`] is a stable snapshot.
//!
//! v9 only. Earlier versions (v8, v7) are pre-R10B and are not
//! parsed. Mnesia `.DCL` transaction logs use a different on-disk
//! format and are read by `crate::disk_log`.

mod error;
mod file;
mod header;
mod iter;
mod probe;

// The term vocabulary this crate hands back: `DetsObject::key` returns
// a `&Term`, `DetsError::Etf` sources an ETF `DecodeError`, and
// `DetsError::PortableHash` sources a `HashError`.
pub use erly_etf::{DecodeError, HashError, Term};

pub use error::DetsError;
pub use file::{DetsFile, DetsObject, parse, parse_permissive};
pub use header::{ClosedStatus, DetsHeader, HashMethod, TableType};
pub use probe::probe;
