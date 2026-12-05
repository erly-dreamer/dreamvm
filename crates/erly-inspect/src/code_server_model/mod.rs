//! Predict what the BEAM code server will do when you load, purge, or
//! delete a module, without touching a live node.
//!
//! Build a [`Snapshot`] of which modules are loaded and which processes
//! hold old code, then call [`would_load`], [`would_purge`],
//! [`would_soft_purge`], [`would_delete`], or [`would_atomic_load`] to get
//! the next snapshot plus a typed outcome describing OTP's behavior
//! (initial load, version shift, auto-purge with killed pids, refusal,
//! and so on). Predicate queries ([`is_safe_to_load`],
//! [`processes_holding_old`], [`versions_present`], [`is_holding_old`])
//! answer specific analyzer questions directly, without inspecting an
//! outcome.
//!
//! ## Quick start
//!
//! ```
//! use std::borrow::Cow;
//! use std::str::FromStr;
//!
//! use erly_symbols::Atom;
//!
//! use erly_inspect::code_server_model::{
//!     would_load, LoadOutcome, ModuleVersion, Snapshot,
//! };
//!
//! let module = Atom::from_str("my_app_worker").unwrap();
//! let v1 = ModuleVersion(Cow::Borrowed("1.0.0"));
//! let v2 = ModuleVersion(Cow::Borrowed("1.1.0"));
//!
//! let snap = Snapshot::default();
//!
//! // First load: the module was not loaded.
//! let (snap, outcome) = would_load(&snap, &module, v1);
//! assert!(matches!(outcome, LoadOutcome::InitialLoad));
//!
//! // Second load with a different version: current shifts to old.
//! let (_snap, outcome) = would_load(&snap, &module, v2);
//! assert!(matches!(outcome, LoadOutcome::LoadedAfterShift));
//! ```
//!
//! ## Background
//!
//! Erlang supports hot code loading: a module can have two versions live
//! at once. The `current` version is reached by fully-qualified calls
//! (`M:F/A`); the `old` version keeps running in processes that have not
//! yet made a fully-qualified call since the last load. Loading a third
//! version purges the existing `old`, killing any process still executing
//! it. `code:purge/1` removes the old version forcefully (killing
//! holders); `code:soft_purge/1` refuses if any holder remains;
//! `code:delete/1` moves current to old without loading a replacement;
//! `code:atomic_load/1` loads a batch all-or-nothing, refusing any module
//! that would need an auto-purge.
//!
//! This crate models those rules as pure functions over an immutable
//! snapshot. Version labels are opaque strings (typically the `-vsn`
//! module attribute or an MD5 of the `Code` chunk); how a label is
//! derived from BEAM bytes is a higher-layer concern. The caller owns
//! label reliability: builds that receive the same label are
//! indistinguishable to the model, so a label must change whenever the
//! code it names changes.
//!
//! ## Main entry points
//!
//! - [`Snapshot`] - the loaded-module table; immutable; cloning copies
//!   the backing map.
//! - [`would_load`] - `code:load_binary/3` (auto-purge) outcome.
//! - [`would_purge`] / [`would_soft_purge`] - brutal vs. refusing purge.
//! - [`would_delete`] - `code:delete/1` (current moves to old).
//! - [`would_atomic_load`] - all-or-nothing multi-module load.
//! - [`is_safe_to_load`] / [`is_safe_to_load_file`] - holder-aware vs.
//!   slot-occupancy safety checks.
//! - [`ModuleState`] / [`ModuleVersion`] - per-module state and the
//!   opaque version label.
//!
//! ## Related crates
//!
//! - `erly-symbols` - the `Atom` and pid types this crate reuses.
//! - `erly_inspect::cluster` - queries code status and object-code locations
//!   on live nodes. It does not yet build [`Snapshot`] values, so snapshots
//!   are currently hand-constructed.
//!
//! ## Runtime stance
//!
//! Pure data, no I/O. No async, no logging, no threads. Every operation
//! returns a new [`Snapshot`] (the original is unchanged) by cloning the
//! backing map, so exploring hypothetical sequences ("load this, then
//! that") needs no defensive cloning at each branch.
//!
//! The model covers the version-slot lifecycle (load, purge, soft-purge,
//! delete, atomic load). It does not model failure conditions outside
//! that lifecycle: `sticky_directory`, `pending_on_load`, `badfile`, or
//! on-load replacement. Treat version labels as identities: equal labels
//! mean the same version. In [`would_load`], reloading the current label
//! is a no-op returning [`LoadOutcome::AlreadyCurrent`]; in
//! [`would_atomic_load`], two occupied slots (`current` and `old`) reject
//! the batch with [`AtomicLoadOutcome::NotPurged`] before comparing labels
//! (matching OTP `erlang:finish_loading/1`), and repeating the current
//! label is a no-op only when `old` is vacant. Reloading a deleted module
//! populates the vacant `current` slot while leaving `old` (and its
//! holders) untouched, ending the deleted state; the resulting loaded
//! module can carry the same label in both `current` and `old`, naming
//! two distinct code areas. Snapshots record known holders of `old` code
//! only (matching `erlang:check_process_code/2`), not processes executing
//! `current`. That
//! OTP check only inspects the live node's `old` slot, so refreshing holder
//! evidence is meaningful only after the corresponding shift or delete has
//! actually occurred on the live peer; a simulated shift cannot synthesize
//! holder evidence for a version still in `current` on the node. Refresh
//! before trusting a "kills nobody" prediction over a shifted snapshot.
mod error;
mod model;
mod operations;
mod queries;

pub use error::CodeServerModelError;
pub use model::{ModuleState, ModuleVersion, Snapshot};
pub use operations::{
    AtomicLoadOutcome, DeleteOutcome, LoadOutcome, PurgeOutcome, SoftPurgeOutcome,
    would_atomic_load, would_delete, would_load, would_purge, would_soft_purge,
};
pub use queries::{
    is_holding_old, is_safe_to_load, is_safe_to_load_file, processes_holding_old, versions_present,
};

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
pub use erly_symbols::{Atom, Pid};
