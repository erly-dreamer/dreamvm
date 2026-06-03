//! Static model of the BEAM code server's loading, purging, and aging rules.
//!
//! See `docs/crates/erly-code-server-model.md` for scope, trust model,
//! performance budget, and test strategy.
//!
//! This crate is layer 5 per ADR 0001. It depends on `erly-symbols` (layer 1)
//! and std only. Sans-io per ADR 0002: no I/O, no async, no logging.
//!
//! The entry point is [`Snapshot`], which describes what the BEAM code server
//! currently has loaded on a given node. The [`would_load`], [`would_purge`],
//! [`would_soft_purge`], [`would_delete`], and [`would_atomic_load`]
//! (multi-module, all-or-nothing) operations each take a snapshot and
//! return a new snapshot plus a typed outcome describing what OTP's code server
//! would do. Predicate queries ([`is_safe_to_load`], [`processes_holding_old`],
//! [`versions_present`], [`is_holding_old`]) answer specific analyzer questions
//! directly without requiring outcome inspection.
//!
//! The model is immutable: every operation returns a new [`Snapshot`] via
//! cheap `BTreeMap` cloning. This lets analyzers explore hypotheticals
//! ("if we load this then that, what happens?") without defensive cloning at
//! every branch.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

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
