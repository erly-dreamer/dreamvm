//! Read-only reader for an offline mnesia data directory.
//!
//! Decode a mnesia directory on disk into typed values: the schema
//! (`schema.DAT`), `disc_copies` snapshots (`.DCD`), transaction redo
//! logs (`.DCL`), and `disc_only_copies` tables (`.DAT`). No running
//! BEAM is needed; this module reads the files directly.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_storage::mnesia::open;
//!
//! let dir = open("/var/lib/mnesia/nonode@nohost")?;
//! let schema = dir.schema();
//! for table in &schema.tables {
//!     let _view = dir.read_table(&table.name)?;
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! ## Background
//!
//! Mnesia is Erlang/OTP's distributed, transactional database. Its
//! on-disk layout mixes two storage formats. Schema metadata and
//! `disc_only_copies` tables are stored as DETS v9 files (`schema.DAT`,
//! `<tab>.DAT`); `disc_copies` tables are stored as `disk_log`
//! halt-logs: a `<tab>.DCD` snapshot plus a `<tab>.DCL` redo log that
//! is replayed on top. This module composes [`crate::dets`] and
//! [`crate::disk_log`] to read a whole directory, and also exposes the
//! per-file parsers for callers that already hold the bytes.
//!
//! If you are coming from Rust and have not worked with mnesia before:
//! the directory this module reads is the one OTP creates under
//! `mnesia_dir` (typically `Mnesia.<node>/`). A snapshot of that
//! directory from a stopped node is enough to read every table the
//! module supports -- the schema, each `disc_copies` table (DCD
//! snapshot plus DCL replay), and each `disc_only_copies` table --
//! together with the filesystem state of artifacts it does not
//! interpret, reported by [`DirectoryState`].
//!
//! ## Main entry points
//!
//! - [`open`] - read a whole mnesia directory from disk, parse its
//!   schema, and return an [`MnesiaDirectory`] for per-table access.
//! - [`MnesiaDirectory::read_table`] - read one table's contents,
//!   choosing the reader by the member files the directory holds and
//!   falling back to the schema's storage class ([`TableView`]).
//! - [`Schema`] / [`Cstruct`] - typed schema metadata for every
//!   table, including storage layout, keypos, attributes, and
//!   indexes. Use [`Cstruct::storage_for_node`] for heterogeneous
//!   clusters.
//! - [`parse_schema`] / [`parse_dcd`] / [`parse_dcl`] /
//!   [`parse_disc_only`] - sans-io parsers for the individual files,
//!   taking a byte slice and returning typed values.
//! - [`DclOp`] - the typed op stream from a `.DCL` redo log.
//! - [`MnesiaError`] - typed errors for each failure mode.
//!
//! ## Related modules and crates
//!
//! - [`crate::dets`] - DETS v9 parser, used for `schema.DAT` and
//!   `disc_only_copies` `.DAT` files.
//! - [`crate::disk_log`] - `disk_log` parser, used for `.DCD` snapshots
//!   and `.DCL` redo logs.
//! - [`erly_etf`] - decodes the Erlang external term payloads inside
//!   every mnesia file.
//! - [`erly_symbols`] - the [`erly_symbols::Atom`] type used for table
//!   and node names.
//!
//! ## Runtime stance and limitations
//!
//! The per-file parsers ([`parse_schema`], [`parse_dcd`], [`parse_dcl`],
//! [`parse_disc_only`]) are sans-io: they take a byte slice and return
//! typed values, with no socket, no runtime, and no threads. The [`open`]
//! directory walker uses `std::fs` synchronously to list the directory
//! and read files on demand.
//!
//! Read-only. This module never writes, locks, or modifies a mnesia
//! directory; it is safe to point at a snapshot from a stopped node.
//! Tables whose storage class is `ram_copies` or an external backend
//! have no on-disk file; [`TableView::RamCopies`] and
//! [`TableView::External`] surface those without fabricating data.

mod cstruct;
mod dcd;
mod dcl;
mod directory;
mod disc_only;
mod error;
mod schema;

// Re-exports of the foreign types surfaced by this module: `parse_disc_only`
// returns `DetsObject`s, `Cstruct::extras` carries `(Atom, Term)` pairs,
// and `MnesiaError::{Schema, Dcd}` source the DETS and disk-log errors.
pub use crate::dets::{DetsError, DetsObject};
pub use crate::disk_log::DiskLogError;
pub use erly_etf::Term;
pub use erly_symbols::Atom;

pub use cstruct::{AccessMode, Cstruct, IndexSpec, Schema, Storage, StorageLayout, TableType};
pub use dcd::parse_dcd;
pub use dcl::{DclOp, parse_dcl};
pub use directory::{DirectoryState, MnesiaDirectory, TableView, open};
pub use disc_only::parse_disc_only;
pub use error::MnesiaError;
pub use schema::parse_schema;
