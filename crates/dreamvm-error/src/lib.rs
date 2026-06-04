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

/// The return value from a BIF dispatch call.
///
/// `Debug` is implemented manually because the `Trap` variant holds a boxed
/// future that is not `Debug`.
///
/// Covers all three exits a BIF can produce:
/// - `Term(t)`: synchronous value -- the normal case.
/// - `Trap(fut)`: the BIF cannot complete synchronously; the future resolves
///   to `Result<Term, Exception>` so async errors can inject an exception at
///   resume. No BIF body emits this yet (chunk 5 wires `trap_io`);
///   the dispatch sites are wired in chunk 3 to install the future on
///   `Process.pending_trap` when a BIF does return `Trap`.
///
/// The outer `Err(Exception)` on `BifFn` covers synchronous raises (badarg,
/// function_clause, etc.).
pub enum BifReturn {
    /// BIF produced a value normally.
    Term(dreamvm_term::Term),
    /// BIF cannot complete synchronously; hand the future to the dispatcher.
    ///
    /// Resolves to `Result<Term, Exception>` so async errors can inject an
    /// exception at resume. No BIF body emits this variant in chunk 1;
    /// it is present so the type system is complete from the start. The
    /// dispatcher routes it through `InterpError::Trapped { future }` →
    /// `Process.pending_trap` (chunk 3); BIF bodies emit it from chunk 5.
    Trap(
        std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<dreamvm_term::Term, Exception>>
                    + Send
                    + 'static,
            >,
        >,
    ),
}

impl From<dreamvm_term::Term> for BifReturn {
    fn from(t: dreamvm_term::Term) -> Self {
        BifReturn::Term(t)
    }
}

impl std::fmt::Debug for BifReturn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BifReturn::Term(t) => f.debug_tuple("Term").field(t).finish(),
            BifReturn::Trap(_) => f.write_str("Trap(<future>)"),
        }
    }
}

/// `PartialEq` for test convenience: two `BifReturn::Term` values are equal iff
/// their terms are equal. `Trap` is never equal to anything -- futures have no
/// identity; equality would require polling.
impl PartialEq for BifReturn {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (BifReturn::Term(a), BifReturn::Term(b)) => a == b,
            _ => false,
        }
    }
}

/// `Clone` for test convenience. Cloning a `Trap` panics -- `Trap` futures are
/// not clonable. A `BifReturn::Trap` is a live in-flight future owned by the
/// interpreter; it is never cloned in production code.
impl Clone for BifReturn {
    fn clone(&self) -> Self {
        match self {
            BifReturn::Term(t) => BifReturn::Term(t.clone()),
            BifReturn::Trap(_) => {
                unreachable!("BifReturn::Trap cannot be cloned -- in-flight futures are not Clone")
            }
        }
    }
}

/// Signature for a hand-written or macro-emitted BIF shim.
///
/// Every BIF crate's dispatch table holds entries of this type. Changing
/// this signature (e.g. for the BifReturn refactor) updates one place.
///
/// The type was previously duplicated verbatim across all 12 BIF crates;
/// it now lives here because `dreamvm-error` already defines `Exception`
/// and is a dependency of every BIF crate.
///
/// Changed in chunk 1 of the trap-state-on-process refactor (#4): the
/// return type is now `Result<BifReturn, Exception>` instead of
/// `Result<Term, Exception>`. The `BifReturn::Trap` variant is present
/// in the type but no BIF body emits it until chunk 5 wires `trap_io`.
pub type BifFn = fn(args: &[dreamvm_term::Term]) -> Result<BifReturn, Exception>;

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
