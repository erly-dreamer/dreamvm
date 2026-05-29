//! Read-only reader for an offline mnesia data directory.
//!
//! Composes [`erly_dets`] (DETS v9: `schema.DAT`,
//! `<tab>.DAT` disc-only tables) and [`erly_disk_log`]
//! (disk_log halt-logs: `<tab>.DCD` snapshots, `<tab>.DCL`
//! redo logs).
//!
//! Layer 3 composition crate. Per-file parsers ([`parse_schema`],
//! [`parse_dcd`], [`parse_dcl`], [`parse_disc_only`]) are sans-io.
//! The directory walker ([`open`]) uses `std::fs` synchronously.
//!
//! See `docs/crates/erly-mnesia.md` for the full scope, format
//! details, and trust model.

#![forbid(unsafe_code)]

mod cstruct;
mod dcd;
mod dcl;
mod directory;
mod disc_only;
mod error;
mod schema;

pub use cstruct::{AccessMode, Cstruct, IndexSpec, Schema, Storage, StorageLayout, TableType};
pub use dcd::parse_dcd;
pub use dcl::{DclOp, parse_dcl};
pub use directory::{DirectoryState, MnesiaDirectory, TableView, open};
pub use disc_only::parse_disc_only;
pub use error::MnesiaError;
pub use schema::parse_schema;
