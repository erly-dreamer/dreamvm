//! Shared registration type for process-aware BIFs.
//!
//! Process-aware BIFs (`#[bif(..., wants_process)]`) take `&Pid`, `&[Term]`
//! and `&mut ProcessTable` -- context the stateless [`dreamvm_error::BifFn`]
//! signature cannot carry. They are collected at link time via the same
//! `inventory` mechanism the stateless `BifRegistration` uses, so the dispatch
//! table can be assembled from every linked crate's `#[bif]` output without a
//! hand-curated static array.
//!
//! ## Why this type lives in `dreamvm-process`
//!
//! [`ProcessBifFn`] names [`ProcessTable`], so the type must sit at or above
//! the process tier. Both `dreamvm-bif-erlang` and `dreamvm-bif-ssl` emit
//! `ProcessBifRegistration` submissions, and `dreamvm-bif-ssl` cannot depend
//! on `dreamvm-bif-erlang` (it would invert the layer DAG). `dreamvm-process`
//! is the shared crate both already depend on, so the canonical type lives
//! here and both crates submit against it -- replacing the two structurally
//! identical `ProcessBifEntry`/`ProcessBifFn` clones the crates used to carry.
//!
//! `dreamvm-error` (which hosts the stateless `BifRegistration`) cannot host
//! this one: `ProcessBifFn` references `ProcessTable`, which lives above the
//! error tier.

use dreamvm_error::NativeOutcome;
use dreamvm_term::{Pid, Term};

use crate::table::ProcessTable;

/// The process-aware BIF function pointer type.
///
/// A process BIF receives the calling process's [`Pid`], its argument slice,
/// and mutable access to the [`ProcessTable`] (for spawn / link / monitor /
/// send / exit and the atom/alias tables). It returns a [`NativeOutcome`]
/// directly (NIF-1: the synchronous-raise path folds into
/// [`NativeOutcome::Except`]).
///
/// This is the canonical definition; `dreamvm-bif-erlang` and
/// `dreamvm-bif-ssl` re-export it rather than declaring their own clones.
pub type ProcessBifFn = fn(caller: &Pid, args: &[Term], table: &mut ProcessTable) -> NativeOutcome;

/// A process-aware BIF registration, submitted via `inventory::submit!` by the
/// `#[bif(..., wants_process)]` macro (and by the handful of hand-written
/// process shims that the macro cannot express).
///
/// `ProcessBifTable::new` (in `dreamvm-bif-erlang`) walks
/// `inventory::iter::<ProcessBifRegistration>()` at VM startup to build the
/// process-BIF dispatch table. Because `inventory` collects per linked binary,
/// the production node picks up both `dreamvm-bif-erlang`'s and
/// `dreamvm-bif-ssl`'s registrations automatically -- no manual `extend_from`
/// aggregation.
#[derive(Clone, Copy)]
pub struct ProcessBifRegistration {
    /// The Erlang module name, e.g. `"erlang"`.
    pub module: &'static str,
    /// The Erlang function name, e.g. `"monitor"`.
    pub function: &'static str,
    /// The Erlang arity.
    pub arity: u32,
    /// Static reduction cost charged to the calling process.
    ///
    /// Used when [`cost_fn`](Self::cost_fn) is `None`. Dynamic costs set this
    /// to zero and supply a callback instead.
    pub cost: u32,
    /// Optional cost callback evaluated against the live BEAM arguments.
    pub cost_fn: Option<dreamvm_error::BifCostFn>,
    /// Cold authoring metadata for cost audit and calibration tooling.
    pub cost_metadata: dreamvm_error::BifCostMetadata,
    /// The process-aware BIF body (via the per-BIF shim the macro generates,
    /// or a hand-written shim of the same signature).
    pub func: ProcessBifFn,
    /// Where this registration was emitted, from `module_path!()` at the
    /// submission site. Used to name BOTH sides of a duplicate-MFA collision
    /// when the dispatch table is built (a collision across two crates is the
    /// diagnostic this field exists to serve).
    pub origin: &'static str,
    /// Cargo package that emitted this registration.
    pub native_impl: &'static str,
}

inventory::collect!(ProcessBifRegistration);
