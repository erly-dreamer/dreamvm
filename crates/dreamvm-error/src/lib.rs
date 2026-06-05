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

/// Traversal order for an ETS fold continuation.
///
/// Pre-snapshot is taken before the fold begins, so `Left` means indices
/// advance 0..n and `Right` means they advance n..0. The kind is kept in
/// the continuation primarily for diagnostic trace; the objects Vec is
/// already ordered correctly before the continuation is constructed.
///
/// Defined here (alongside `BifReturn` and `ApplyFunContinuation`) so that
/// `dreamvm-process` can carry a `PendingApplyFun` without depending on the
/// ETS crate.
#[derive(Debug, Clone, PartialEq)]
pub enum EtsFoldKind {
    /// Fold left: iterate objects in ascending index order.
    Left,
    /// Fold right: iterate objects in descending index order.
    Right,
}

/// Typed continuation for a higher-order BIF that has called `apply_fun` and
/// needs to resume after the closure parks (receive / yield / async trap).
///
/// Lives in `dreamvm-error` (alongside `BifReturn`) so both `dreamvm-process`
/// (layer 6, carries the continuation on `PendingApplyFun`) and
/// `dreamvm-interp` (layer 7, installs and consumes it at the dispatch sites)
/// can name the type without a same-layer cycle. `dreamvm-bif-traits` already
/// depends on `dreamvm-error`, so placing the enum here avoids that cycle.
///
/// Variants are added one-per-migrated HO BIF (#54 chunks 4-5). The enum is
/// empty for chunks 1-3 (infrastructure install); the dispatcher arm that
/// produces a `PendingApplyFun` is wired but never reached until a BIF emits
/// `BifReturn::ApplyFunCall`.
#[derive(Debug, Clone, PartialEq)]
pub enum ApplyFunContinuation {
    /// `maps:update_with/3` -- single fun call on the matched entry.
    ///
    /// Installed when the closure parks mid-call. On resume, the closure
    /// result becomes the new value at `idx` inside `pairs`, and the
    /// updated map is returned.
    MapsUpdateWith3 {
        /// The map's key-value pairs as a flat Vec (snapshot at BIF entry).
        pairs: Vec<(dreamvm_term::Term, dreamvm_term::Term)>,
        /// The matched key (already found; used for the resume splice).
        key: dreamvm_term::Term,
        /// Index into `pairs` for the matched entry.
        idx: usize,
    },
    /// `maps:update_with/4` -- single fun call on the matched entry (with
    /// default). Same resume shape as `MapsUpdateWith3`.
    MapsUpdateWith4 {
        /// The map's key-value pairs as a flat Vec (snapshot at BIF entry).
        pairs: Vec<(dreamvm_term::Term, dreamvm_term::Term)>,
        /// The matched key.
        key: dreamvm_term::Term,
        /// Index into `pairs` for the matched entry.
        idx: usize,
    },
    /// `ets:foldl/3` or `ets:foldr/3` -- loop over a pre-snapshotted object
    /// Vec. The registry borrow is released before fold entry, so the
    /// continuation owns the snapshot.
    EtsFold {
        /// Pre-snapshotted objects in traversal order (already oriented for
        /// `kind`; `next_idx` advances 0..objects.len()).
        objects: Vec<dreamvm_term::Term>,
        /// Index of the next object to pass to the closure.
        next_idx: usize,
        /// Current accumulator (updated after each successful closure call).
        acc: dreamvm_term::Term,
        /// The user-supplied fold fun term.
        fun_term: dreamvm_term::Term,
        /// Traversal direction (informational; objects are pre-ordered).
        kind: EtsFoldKind,
    },
}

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
/// - `ApplyFunCall(cont)`: a higher-order BIF has set up closure entry on
///   the process and wants the dispatcher to run it through the normal
///   preemptible dispatch loop. The continuation carries the HO BIF's
///   iteration state so it can resume when the closure returns.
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
    /// A higher-order BIF set up closure entry on the process and wants
    /// the dispatcher to run the closure body through the normal preemptible
    /// dispatch loop. The continuation carries the HO BIF's iteration state.
    ///
    /// No BIF body emits this variant in chunks 1-3 (infrastructure install);
    /// it is present so the dispatcher arm compiles from the start. BIF bodies
    /// emit it from chunk 4 onward (`maps:update_with`, `ets:foldl/foldr`).
    ApplyFunCall {
        /// The HO BIF's saved iteration state. Installed on
        /// `Process.pending_apply_fun` by the dispatcher; consumed at
        /// `APPLY_FUN_RETURN_SENTINEL` pop to re-invoke the HO BIF's resume
        /// hook with the closure's result.
        cont: ApplyFunContinuation,
    },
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
            BifReturn::ApplyFunCall { cont } => {
                f.debug_struct("ApplyFunCall").field("cont", cont).finish()
            }
        }
    }
}

/// `PartialEq` for test convenience: two `BifReturn::Term` values are equal iff
/// their terms are equal. `Trap` is never equal to anything -- futures have no
/// identity; equality would require polling. `ApplyFunCall` compares by
/// continuation identity.
impl PartialEq for BifReturn {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (BifReturn::Term(a), BifReturn::Term(b)) => a == b,
            (BifReturn::ApplyFunCall { cont: a }, BifReturn::ApplyFunCall { cont: b }) => a == b,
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
            BifReturn::ApplyFunCall { cont } => BifReturn::ApplyFunCall { cont: cont.clone() },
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

/// A BIF registration submitted via `inventory::submit!` by the `#[bif]` macro.
///
/// Each `#[bif]`-annotated function (for non-process-aware BIFs) emits one
/// `inventory::submit!{ BifRegistration { ... } }` that lands in the linker
/// section collected by `inventory::iter::<BifRegistration>()`.
///
/// `BifTable::new()` (in `dreamvm-bif-erlang`) walks that iterator to build
/// the merged dispatch table at VM startup. This replaces the per-crate
/// `BIF_REGISTRY: &[BifEntry]` static arrays and the manual
/// `table.extend(crate::BIF_REGISTRY.iter()...)` calls in `build_bif_table`.
///
/// ## Why this lives in `dreamvm-error`
///
/// `dreamvm-error` already owns `BifFn` and `BifReturn`; every BIF crate
/// depends on it. The macro emits `::dreamvm_error::BifRegistration { ... }`,
/// which resolves in the consumer's link context. The macro crate itself has
/// no runtime dependency on `dreamvm-error` -- the type reference is purely
/// in the emitted token stream.
#[derive(Clone, Copy)]
pub struct BifRegistration {
    /// The Erlang module name, e.g. `"erlang"`.
    pub module: &'static str,
    /// The Erlang function name, e.g. `"+"`.
    pub function: &'static str,
    /// The Erlang arity.
    pub arity: u32,
    /// Reduction cost charged to the calling process.
    pub cost: u32,
    /// The BIF body function pointer (via per-arity shim generated by `#[bif]`).
    pub func: BifFn,
}

inventory::collect!(BifRegistration);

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
