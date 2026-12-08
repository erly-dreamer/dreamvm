//! Inspect Erlang tables and logs offline, or write a snapshot for Erlang to restore.
//!
//! An Erlang Term Storage (ETS) snapshot is a disk log whose first entry
//! describes the table and whose subsequent entries contain its objects.
//! The default features include both layers. To see the framing on its own,
//! make a halt log with one External Term Format (ETF) integer in it.
//!
//! ```rust
//! # #[cfg(feature = "disk-log")] {
//! use erly_storage::disk_log::{Term, encode_halt_log, parse_segment};
//!
//! let forty_two = [131, 97, 42]; // Erlang's term_to_binary(42).
//! let bytes = encode_halt_log([forty_two]).unwrap();
//! let segment = parse_segment(&bytes).unwrap();
//! let mut entries = segment.entries();
//!
//! assert_eq!(entries.next().unwrap().unwrap().term, Term::SmallInteger(42));
//! assert!(entries.next().is_none());
//! # }
//! ```
//!
//! The first entry holds the original number and the iterator ends there.
//! For a table backup, the ETS reader also exposes its name, key position,
//! and any count or digest trailer that accompanied the objects.
//!
//! ## Choose a reader by what Erlang wrote
//!
//! - `ets` (default) reads and writes `ets:tab2file` snapshots. Start with
//!   `ets::open` for a path or `ets::parse` for a buffer.
//! - `disk_log` parses segments and wrap-log index and size files, and writes
//!   halt logs. Enable it directly with `disk-log` or through `ets`.
//! - `dets` reads DETS v9 files, Erlang's disk-backed term tables. Iterate
//!   their objects from an input slice.
//! - `mnesia` opens an offline database directory and connects its schema to
//!   the corresponding table and log files. It enables `dets` and `disk-log`.
//!
//! The codecs take bytes in memory. Helpers that take paths perform synchronous
//! filesystem I/O, including the Mnesia directory reader.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(feature = "dets")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod dets;
#[cfg(feature = "disk-log")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod disk_log;
#[cfg(feature = "ets")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod ets;
#[cfg(feature = "mnesia")]
#[allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod mnesia;
