//! Parse and write OTP `disk_log` internal-format files.
//!
//! `disk_log` is OTP's durable append-only log. Mnesia writes its
//! transaction commit log (`.DCL` files) in this format, ETS
//! `tab2file/2,3` snapshots wrap a `disk_log` segment as their outer
//! container, and SASL uses it for some crash reports. This crate
//! reads those files into typed values and writes cleanly-closed
//! halt-logs back out as bytes OTP accepts.
//!
//! ## Quick start
//!
//! ```
//! use erly_storage::disk_log::{encode_halt_log, parse_segment};
//! use erly_etf::Term;
//!
//! // Frame one ETF-encoded term as a cleanly-closed halt-log, then
//! // parse it back.
//! let payload = erly_etf::encode_with_prefix(&Term::SmallInteger(42));
//! let bytes = encode_halt_log([payload.as_slice()]).unwrap();
//!
//! let segment = parse_segment(&bytes).unwrap();
//! let entries: Vec<_> = segment.entries().collect::<Result<_, _>>().unwrap();
//! assert_eq!(entries.len(), 1);
//! assert_eq!(entries[0].term, Term::SmallInteger(42));
//! ```
//!
//! ## Background
//!
//! `disk_log` ships two flavours. A *halt* log is a single file that
//! grows until the writer halts it. A *wrap* log is a fixed set of
//! equal-size segment files that rotate. Every entry is framed by a
//! small header (`[size:32, magic:32]`) and the payload is an ETF
//! blob (Erlang external term format, decoded by [`erly_etf`]). Large
//! entries (declared size >= 65528 bytes) carry an additional 16-byte
//! MD5 of the size word, which the parser verifies inline before
//! trusting the declared length.
//!
//! If you are coming from Rust and have not worked with Erlang before:
//! `disk_log` is a durable append-only journal in OTP's standard
//! library, comparable to a write-ahead log. The two OTP entry points
//! a Rust caller usually reimplements are `disk_log:open/1` (start
//! a log) and `disk_log:chunk/2` (iterate entries); this crate gives
//! you the iteration directly over a byte slice, no Erlang process
//! required.
//!
//! ## Main entry points
//!
//! Reading:
//! - [`parse_segment`] - parse one halt-log file or one wrap-log
//!   segment file. Returns a [`DiskLogSegment`] you iterate for
//!   entries.
//! - [`DiskLogSegment::entries`] - lazy iterator yielding one
//!   [`DiskLogEntry`] per logged term, with on-disk byte offsets.
//!   Errors (bad magic, MD5 mismatch, ETF decode failure) surface as
//!   `Err` items and the scan resumes after them, matching OTP's
//!   `read_only` chunker. A frame cut short by the end of the file
//!   (including a wrong MD5 with nothing after it) yields one diagnostic,
//!   `EntrySizeOverflow` or `EntryBadMd5`, and ends the scan, as OTP keeps
//!   that frame's boundary instead of reading inside it.
//! - [`parse_index`] - parse a wrap-log `.idx` sidecar (current
//!   segment plus per-segment counters).
//! - [`parse_size`] - parse a wrap-log `.siz` sidecar (max segment
//!   size and count).
//! - [`probe`] - cheap magic check for routing bytes to the right
//!   parser when a tool reads several BEAM formats.
//!
//! Writing:
//! - [`encode_halt_log`] - frame a sequence of already-encoded item
//!   payloads into a cleanly-closed internal-format halt-log (sans-io:
//!   bytes in, bytes out). Output round-trips through [`parse_segment`].
//!   Fails with [`DiskLogError::ItemTooLarge`] when an item exceeds the
//!   32-bit size word.
//! - [`write_halt_log`] - the same encoder plus a whole-file
//!   `std::fs::write`.
//!
//! ## Related modules
//!
//! - [`erly_etf`] - the external term format decoder used for each
//!   entry's payload.
//! - `crate::ets` - reads and writes ETS `tab2file/2,3` snapshots,
//!   whose outer container is a `disk_log` segment. Bytes that probe
//!   as `disk_log` may be ETS snapshots; disambiguation happens at
//!   parse.
//! - `crate::dets` (feature-gated) - sibling format reader for OTP
//!   DETS on-disk tables: a mnesia directory's `schema.DAT` and
//!   `disc_only_copies` `.DAT` files. The same directory's `.DCD`
//!   snapshots and `.DCL` redo logs are `disk_log` files, read here.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads, no logging. The
//! parsers take a byte slice and return typed values; the writer
//! takes bytes and returns bytes or a size error (with [`write_halt_log`] as a thin
//! `std::fs::write` wrapper).
//!
//! Wrap-log multi-segment orchestration (which segment is oldest,
//! walking segments in arrival order) is composed on top of
//! [`parse_index`] by callers. The crate does not take a directory
//! or open files on its own.
//!
//! Only internal-format files are handled. OTP's external-format
//! `disk_log` files share the 8-byte file header but carry no
//! per-entry framing; callers that know they have one should slice
//! off the header themselves. Repair (`{repair, force}`) and live
//! append-mode writing are out of scope.

mod entry;
mod error;
mod index;
mod probe;
mod segment;
mod size;
mod write;

// `DiskLogEntry::term` is a `Term` and `DiskLogError::Etf` sources an
// ETF `DecodeError`; both are handed to callers by this crate.
pub use erly_etf::{DecodeError, Term};

pub use entry::DiskLogEntry;
pub use error::DiskLogError;
pub use index::{DiskLogIndex, parse_index};
pub use probe::probe;
pub use segment::{DiskLogSegment, SegmentHeader, SegmentStatus, parse_segment};
pub use size::{DiskLogSize, parse_size};
pub use write::{HaltLogEncoder, encode_halt_log, write_halt_log};
