//! View over Erlang `.appup` release-upgrade term shapes.
//!
//! An `.appup` file contains one Erlang term:
//! `{Vsn, [{UpFromVsn, Instructions}], [{DownToVsn, Instructions}]}`.
//! This crate accepts that term (as a [`rizer_etf::Term`]), validates its
//! structure, materialises defaults, and returns a typed [`Appup`] value.
//!
//! # Entry points
//!
//! - [`from_term`]: parse a `Term` into an `Appup`.
//! - [`print_appup`]: pretty-print an `Appup` as source-level Erlang.
//! - [`print_instruction`]: pretty-print a single `Instruction`.
//!
//! # Design notes
//!
//! `from_term` is the only entry point at v0.1. End-to-end source-bytes
//! parsing (`from_source_bytes`) arrives in a follow-on release when
//! `rizer-erl-term` (the shared Erlang term-source parser) lands. See
//! the scope doc for the engineering reason.
//!
//! Source order is preserved in `upgrades` and `downgrades`. OTP's
//! `appup_search_for_version/2` is a linear walk; reordering would change
//! matcher behaviour for overlapping regex entries.
//!
//! Layer 3 per ADR 0001 (depends on `rizer-symbols` and `rizer-etf`).
//! Sans-io per ADR 0002. No `unsafe`.
//!
//! See `docs/crates/rizer-appup.md` for the full scope, performance
//! budget, test strategy, and open questions.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub(crate) mod parse;
mod print;
mod types;

pub mod error;

pub use error::{AppupError, ToplevelDetail, VersionSide};
pub use print::{print_appup, print_instruction};
pub use types::{
    AddApplicationInstruction, AddModuleInstruction, ApplicationStartType, Appup, Change,
    CodeChangeMode, DeleteModuleInstruction, Instruction, LoadLowInstruction,
    LoadModuleInstruction, ModType, PurgeKind, RemoveLowInstruction, SuspendTarget, SuspendTimeout,
    SyncNodesSource, UpdateInstruction, Version, VersionMatch, VersionRegex, VersionedInstructions,
};

/// Parse a [`rizer_etf::Term`] into a typed [`Appup`].
///
/// The input must be the single term from an Erlang `.appup` file as
/// produced by `file:consult/1` (typically re-encoded as ETF for offline
/// consumption). All instruction defaults are materialised on parse;
/// consumers always see a fully-populated value.
///
/// Errors carry no source positions -- `.appup` terms have none.
pub fn from_term(term: &rizer_etf::Term) -> Result<Appup, AppupError> {
    parse::from_term(term)
}
