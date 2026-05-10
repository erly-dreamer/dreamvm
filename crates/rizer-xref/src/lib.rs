//! Static cross-reference analyser for BEAM modules (modules-mode).
//!
//! Given a slice of parsed BEAM files plus an optional library-module
//! collection, `rizer-xref` reports:
//!
//! - **Undefined functions**: imports that resolve to no known module and
//!   function in the analysed set or library (BIFs are excluded).
//! - **Unused exports**: functions a module exports but that are never
//!   imported from any other analysed module.
//! - **Module call graph**: directed edges between modules derived from
//!   import tables.
//! - **Deprecated functions called**: imports whose target is marked
//!   deprecated via the `-deprecated(...)` attribute on the defining module.
//!
//! This crate is **modules-mode** only (v0.1), operating on `ImpT`/`ExpT`/
//! `Attr` chunks. Functions-mode (AST-level callgraph, locals_not_used) is
//! deferred to v0.2. See the scope doc for the full rationale.
//!
//! Layer 5 per ADR 0001. Sans-io per ADR 0002. Differential oracle per
//! ADR 0008. Public surface declared in `docs/crates/rizer-xref.md`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub(crate) mod analyze;
pub mod bif;
pub(crate) mod deprecated;

mod error;
mod types;

pub use error::XrefError;
pub use types::{FunctionId, LibraryModule, ModuleEdge, XrefReport};

pub use rizer_beam_format::ChunkId;

/// Run cross-reference analysis over `modules` (the analysed set).
///
/// `library_exports` lists exports of modules that are reachable but not
/// analysed (e.g. OTP stdlib). They are treated as "defined" but never as
/// targets of unused-export or undefined-function reports.
///
/// BIFs (functions implemented natively in `erts`, e.g.
/// `erlang:atom_to_list/1`) are never reported as undefined, per OTP
/// xref's behaviour.
///
/// All result vectors are sorted and duplicate-free, mirroring OTP xref's
/// "sorted, duplicate-free list" guarantee.
pub fn analyze<'a>(
    modules: &'a [&'a ParsedBeam<'a>],
    library_exports: &'a [LibraryModule],
) -> Result<XrefReport, XrefError> {
    analyze::analyze(modules, library_exports)
}

use rizer_beam_format::ParsedBeam;
