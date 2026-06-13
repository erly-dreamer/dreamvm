//! Read-only parser for OTP `disk_log` internal-format files,
//! including mnesia `.DCL` transaction-log files (which are
//! standard internal-format halt-logs).
//!
//! Reference: `~/github/erlang/otp/lib/kernel/src/disk_log.hrl`
//! and `~/github/erlang/otp/lib/kernel/src/disk_log_1.erl`.
//! Public surface declared in `docs/crates/erly-disk-log.md`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod entry;
mod error;
mod index;
mod probe;
mod segment;
mod size;
mod write;

pub use entry::DiskLogEntry;
pub use error::DiskLogError;
pub use index::{DiskLogIndex, parse_index};
pub use probe::probe;
pub use segment::{DiskLogSegment, SegmentHeader, SegmentStatus, parse_segment};
pub use size::{DiskLogSize, parse_size};
pub use write::{encode_halt_log, write_halt_log};
