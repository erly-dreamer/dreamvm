//! View over Erlang `.relup` release-upgrade script term shapes.
//!
//! A `.relup` file contains one Erlang term:
//! `{Vsn, [{UpFromVsn, Descr, Instructions}], [{DownToVsn, Descr, Instructions}]}`.
//! This crate accepts that term (as a [`rizer_etf::Term`]), validates its
//! structure, and returns a typed [`Relup`] value with each low-level
//! instruction as a [`LowLevelInstruction`] variant.
//!
//! # Key differences from `rizer-appup`
//!
//! - Script entries are **3-tuples** `{Vsn, Descr, Instructions}`, not
//!   2-tuples. A 2-tuple at this position is `RelupError::MalformedScriptEntry`.
//! - Version strings must be `string()` (charlist). Binary is not valid;
//!   regex resolution happens in `systools:make_relup` before the relup is
//!   written. A binary version surfaces as `RelupError::MalformedVersion`.
//! - Only **low-level** instructions are accepted. High-level appup tags
//!   (`update`, `load_module`, `add_module`, `delete_module`,
//!   `add_application`, `remove_application`, `restart_application`)
//!   surface as `RelupError::HighLevelInstructionInRelup`.
//!
//! # Entry points
//!
//! - [`from_term`]: parse a `Term` into a `Relup`.
//! - [`print_relup`]: pretty-print a `Relup` as source-level Erlang.
//! - [`print_low_level_instruction`]: pretty-print a single `LowLevelInstruction`.
//!
//! # Re-exported types from `rizer-appup`
//!
//! Per-variant instruction types are re-used from `rizer-appup` (ADR 0009
//! same-layer DAG). Duplicate definitions would drift; re-use is correct.
//!
//! # Design notes
//!
//! `from_term` is the only entry point at v0.1. End-to-end source-bytes
//! parsing (`from_source_bytes`) arrives in a follow-on release when
//! `rizer-erl-term` (the shared Erlang term-source parser) lands.
//!
//! Source order is preserved in `upgrades` and `downgrades`. The
//! `release_handler` selects scripts positionally; reordering changes
//! which script runs for a given version.
//!
//! Layer 3 per ADR 0001 (same-layer DAG above `rizer-appup` per ADR 0009).
//! Sans-io per ADR 0002. No `unsafe`.
//!
//! See `docs/crates/rizer-relup.md` for the full scope, performance budget,
//! test strategy, and open questions.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub(crate) mod parse;
mod print;
mod types;

pub mod error;

pub use error::{RelupError, ToplevelDetail, VersionSide};
pub use print::{print_low_level_instruction, print_relup};
pub use types::{LowLevelInstruction, Relup, Version, VersionedScript};

// Re-export per-variant instruction types from rizer-appup (ADR 0009).
pub use rizer_appup::{
    CodeChangeMode, LoadLowInstruction, PurgeKind, RemoveLowInstruction, SuspendTarget,
    SuspendTimeout, SyncNodesSource,
};

/// Parse a [`rizer_etf::Term`] into a typed [`Relup`].
///
/// The input must be the single term from an Erlang `.relup` file as
/// produced by `file:consult/1` (typically re-encoded as ETF for offline
/// consumption). Only low-level instructions are accepted; high-level
/// appup tags surface as [`RelupError::HighLevelInstructionInRelup`].
///
/// Errors carry no source positions -- `.relup` terms have none.
pub fn from_term(term: &rizer_etf::Term) -> Result<Relup, RelupError> {
    parse::from_term(term)
}
