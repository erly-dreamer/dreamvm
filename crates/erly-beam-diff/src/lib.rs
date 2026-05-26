//! Structural diff over two compiled BEAM modules.
//!
//! Input is a pair of [`CompiledModule`] values (typically produced
//! from a [`erly_beam_format::ParsedBeam`] via [`from_parsed_beam`]);
//! output is a [`ModuleDiff`] enumerating what changed across exports,
//! imports, attributes, behaviours, compile info, and the absform-
//! derived surface (when `Dbgi` is present on both sides).
//!
//! The crate decides nothing about whether a change is *safe* for hot
//! code reload -- that is the HCR safety analyser's job at a higher tier
//! (in rizer-tools); this crate only surfaces the *shape* of the change,
//! deduplicated
//! and normalised, so consumers do not redo per-chunk sifting work.
//!
//! See `docs/crates/erly-beam-diff.md` for scope, performance budget,
//! test strategy, trust model, and the open questions whose
//! resolution will affect the type bodies below.
//!
//! Layer 3 per ADR 0001 (depends on `erly-symbols`, `erly-beam-format`,
//! `erly-erl-ast`, and `erly-etf`). Sans-io per ADR 0002.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod build;
mod diff;
mod error;
mod types;

pub use erly_etf::TermDescription;
pub use error::BeamDiffError;
pub use types::{
    AbsformDiff, AttributeValueDiff, AttributesDiff, BehavioursDiff, CallbacksPresenceDiff,
    CompileInfoDiff, CompiledModule, ExportsDiff, FunctionsPresenceDiff, ImportsDiff, ModuleDiff,
    ModuleNameDiff, RecordFieldsDiff, RecordsDiff,
};

use erly_beam_format::ParsedBeam;

/// Build a [`CompiledModule`] from a borrowed [`ParsedBeam`].
///
/// Pulls the relevant chunks (`ExpT`, `ImpT`, `Attr`, `CInf`, `Dbgi`)
/// via the `ParsedBeam` accessors and decodes each. Stripped binaries
/// (`Dbgi` absent or non-Erlang) flow into `abstract_form: None`; the
/// downstream diff degrades gracefully to chunk-only comparison.
///
/// Errors:
/// - [`BeamDiffError::BeamFormat`] if a chunk decode fails upstream.
/// - [`BeamDiffError::ErlAst`] if absform parsing fails.
/// - [`BeamDiffError::MissingModuleAtom`] if the input has no atom-table
///   entry (rare; representable for hand-rolled inputs).
pub fn from_parsed_beam(parsed: &ParsedBeam<'_>) -> Result<CompiledModule, BeamDiffError> {
    build::from_parsed_beam(parsed)
}

/// Walk two [`CompiledModule`] values once and produce a
/// [`ModuleDiff`].
///
/// Total over both inputs. By construction-time both inputs were
/// valid enough to build, so the diff itself cannot fail. Each axis
/// is computed independently.
pub fn diff_modules(left: &CompiledModule, right: &CompiledModule) -> ModuleDiff {
    diff::diff_modules(left, right)
}
