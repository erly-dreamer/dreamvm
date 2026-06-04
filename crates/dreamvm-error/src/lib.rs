//! `dreamvm-error`: DREAM's exception machinery.
//!
//! Owns the three-class taxonomy (`error` / `exit` / `throw`), the runtime
//! `Exception` value, the `freason`-compatible flag layout, stack-trace
//! capture, and the data shapes `dreamvm-interp` uses for try/catch
//! unwinding.
//!
//! ## What this crate owns
//!
//! - [`Exception`] -- the process-local exception value set on raise,
//!   cleared on catch.
//! - [`Class`] -- the three-class taxonomy.
//! - [`ExceptionFlags`] -- packed `u16` mirroring BEAM's `freason` bits
//!   (`erts/emulator/beam/error.h`).
//! - [`StackTrace`] / [`StackFrame`] / [`Location`] -- raw stack capture;
//!   capped at [`DEFAULT_BACKTRACE_SIZE`] by default.
//! - [`CatchFrame`] -- the data shape pushed at a `try` entry; the
//!   dispatch-loop unwinding that consumes it lives in `dreamvm-interp`.
//! - [`AtomInterner`] -- the interface for materialising atom `Term`s at
//!   exception-construction time; implemented by `dreamvm-atom-table`.
//!
//! ## What this crate does not own
//!
//! - Dispatch-loop unwinding (walking the virtual stack to the nearest
//!   `CatchFrame`) -- that lives in `dreamvm-interp`.
//! - Atom table management -- `dreamvm-atom-table` at the same layer.
//! - Cross-process exit signals / link propagation -- `dreamvm-process`
//!   at v0.2+.
//!
//! ## Layer
//!
//! Layer 5. Depends on `dreamvm-term` (layer 4) and `erly-symbols`.
//! Pure data and algorithms; no async, no I/O (ADR 0002).

mod catch_frame;
mod class;
mod exception;
mod flags;
mod interner;
mod stack_trace;

pub use catch_frame::CatchFrame;
pub use class::Class;
pub use exception::Exception;
pub use flags::ExceptionFlags;
pub use interner::AtomInterner;
pub use stack_trace::{Location, StackFrame, StackTrace};

/// Signature for a hand-written or macro-emitted BIF shim.
///
/// Every BIF crate's dispatch table holds entries of this type. Changing
/// this signature (e.g. for the BifReturn refactor) updates one place.
///
/// The type was previously duplicated verbatim across all 12 BIF crates;
/// it now lives here because `dreamvm-error` already defines `Exception`
/// and is a dependency of every BIF crate.
pub type BifFn = fn(args: &[dreamvm_term::Term]) -> Result<dreamvm_term::Term, Exception>;

/// Default maximum stack-trace depth.
///
/// Matches OTP's `DEFAULT_BACKTRACE_SIZE` (`erts/emulator/beam/error.h:207`).
/// The scope doc recorded an open question of 32 vs 8; this implementation
/// resolves it at 8 to match OTP's default. Configurable at v0.2+ via
/// `Vm::set_backtrace_depth`.
///
/// OTP source: `erts/emulator/beam/error.h`, line 207:
/// `#define DEFAULT_BACKTRACE_SIZE 8`
pub const DEFAULT_BACKTRACE_SIZE: usize = 8;
