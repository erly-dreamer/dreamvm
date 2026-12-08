//! Read trace files and profiler reports from an Erlang node in a standalone Rust tool.
//!
//! When a trace port falls behind, its capture includes a record of how many
//! events it dropped. The default `events` reader lets a viewer distinguish
//! that gap from an idle process, even with just the bytes of a saved trace.
//!
//! ```rust
//! # #[cfg(feature = "events")] {
//! use erly_trace::events::{TraceEvent, events};
//!
//! let record = [1, 0, 0, 0, 3];
//! let mut capture = events(&record);
//! assert!(matches!(capture.next(), Some(Ok(TraceEvent::Drop(3)))));
//! assert!(capture.next().is_none());
//! # }
//! ```
//!
//! This record has no event body. Its last four bytes hold the count, so one
//! five-byte record can explain a gap of several events.
//!
//! ## From capture to report
//!
//! - `events` (default) yields typed calls, sends, receives, and other events
//!   from binary `dbg` traces. Use `events::event_stream` to scan past
//!   framing damage and report where the trace resumes.
//! - Enable `profilers` for `cprof` call counts, `eprof` analysis text,
//!   `fprof` trace files and timing analysis, and `msacc` thread statistics.
//!   This also provides `ttb` session-directory readers and `continuous`
//!   for coordinating profiler sampling.
//! - Enable `cover` for coverage exports or `instrument` for the allocation
//!   and carrier terms returned by OTP. The latter is included in `profilers`.
//!
//! Byte and term decoders are sans-I/O. File and directory readers perform
//! synchronous I/O, so callers can also feed a capture they obtained elsewhere.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(feature = "profilers")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod continuous;
#[cfg(feature = "cover")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod cover;
#[cfg(feature = "profilers")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod cprof;
#[cfg(feature = "profilers")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod eprof;
#[cfg(feature = "events")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod events;
#[cfg(feature = "profilers")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod fprof;
#[cfg(feature = "instrument")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod instrument;
#[cfg(feature = "profilers")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod msacc;
#[cfg(feature = "profilers")]
#[allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod ttb;
