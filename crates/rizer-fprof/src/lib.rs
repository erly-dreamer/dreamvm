//! Read-only reader for OTP fprof binary trace files.
//!
//! Composes [`rizer_trace_events::frames`] for the binary file
//! framing (5-byte header + ETF body, defined by `dbg.erl`'s
//! `read_term/2` at lines 2667-2693) and decodes the
//! fprof-dialect terms (the `{cp, CP}` annotation on call
//! records is fprof-specific) locally.
//!
//! Layer 3 composition crate. [`parse`] is sans-io; [`open`]
//! uses `std::fs` synchronously.
//!
//! See `docs/crates/rizer-fprof.md` for the full scope, format
//! details, and trust model.
//!
//! ## Quick start
//!
//! ```no_run
//! let profile = rizer_fprof::open("fprof.trace").unwrap();
//! for event in profile.events() {
//!     println!("{event:?}");
//! }
//! ```

#![forbid(unsafe_code)]

mod error;
mod event;
mod flags;
mod parse;
mod profile;

pub use error::FprofError;
pub use event::{FprofEvent, FprofMfa, FprofMfaArgs, GcKind};
pub use flags::ObservedFlags;
pub use profile::{FprofProfile, open, parse};

// Re-export canonical types from rizer-trace-events so consumers do
// not need a direct dep on that crate.
pub use rizer_trace_events::{ExceptionClass, Timestamp};
