//! Read-only parser for OTP `ets:tab2file/2,3` snapshot files.
//!
//! An `.ets` file is a `disk_log` halt-log with internal format. The first
//! item is the ETS metadata header tuple; subsequent items are the table
//! objects; the optional last item -- when `extended_info` is non-empty at
//! write time -- is the `['$end_of_table', InfoList]` trailer.
//!
//! This crate composes [`erly_disk_log::parse_segment`] for framing and
//! decodes the ETS-specific item shape on top.
//!
//! Layer 3 composition crate. [`parse`] is sans-io; [`open`] uses `std::fs`
//! synchronously. No tokio, no async-std, no salsa. See
//! `docs/crates/erly-ets-snapshot.md` for scope, format details, and the
//! trust model.
//!
//! ## Quick start
//!
//! ```no_run
//! let snapshot = erly_ets_snapshot::open("my_table.ets").unwrap();
//! println!("table: {:?}", snapshot.header().name);
//! println!("kind:  {:?}", snapshot.header().kind);
//! println!("rows:  {}", snapshot.objects().len());
//! if snapshot.verify_count() {
//!     println!("object count verified");
//! }
//! if let Some(ok) = snapshot.verify_md5() {
//!     println!("MD5 trailer: {}", if ok { "ok" } else { "MISMATCH" });
//! }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod parse;
mod probe;
mod types;
mod write;

pub use error::EtsSnapshotError;
pub use probe::probe;
pub use types::{EtsExtendedInfo, EtsHeader, EtsKind, EtsProtection, EtsSnapshot, EtsTrailer};
pub use write::{encode_snapshot, write_snapshot};

use std::path::Path;

/// Open an ETS snapshot file.
///
/// Reads the file, validates the `disk_log` framing, decodes the ETS header
/// tuple, collects the object items, and parses the trailer (if present).
///
/// This function never panics on user input. All shape errors surface as
/// typed [`EtsSnapshotError`] variants.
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

/// Parse ETS snapshot bytes (sans-io).
///
/// Same parse path that [`open`] uses, without the filesystem read.
///
/// Returns `Err` for any structural problem: bad `disk_log` magic, missing
/// mandatory header key, unsupported version, invalid or missing trailer.
/// Never panics on user input.
pub fn parse(bytes: &[u8]) -> Result<EtsSnapshot, EtsSnapshotError> {
    parse::parse_bytes(bytes)
}
