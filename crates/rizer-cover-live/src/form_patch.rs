//! Form-patch instrumentation path (chunk B stub).
//!
//! This module is scaffolded for chunk A. The entry-point function bodies
//! are `unimplemented!()` pending the chunk-B companion extension, which
//! adds `rizer_companion:compile_forms_and_load/2` and implements the
//! rewrite + reload pipeline.
//!
//! Chunk B: form-patch path + `rizer_companion` compile-and-load helper
//! extension.

use rizer_symbols::Atom;

use crate::error::CoverLiveError;
use crate::types::{CoverageMode, CoverageSnapshot};

/// Instrument a list of modules on the peer using the form-patch path.
///
/// Reads `Dbgi` forms via `rizer-beam-format` + `rizer-erl-ast`, runs them
/// through the `rizer-erl-rewrite` `Instrument` pass, recompiles via
/// `compile:forms/2`, and hot-loads the instrumented module via
/// `rizer_companion:compile_forms_and_load/2`.
///
/// Chunk-B stub: `unimplemented!()` until the companion extension lands.
#[allow(dead_code)]
pub(crate) fn instrument(
    _modules: &[Atom],
    _mode: CoverageMode,
) -> Result<Vec<Atom>, CoverLiveError> {
    unimplemented!("rizer-cover-live chunk B: form-patch instrument path")
}

/// Snapshot counters for the instrumented modules via the form-patch path.
///
/// Chunk-B stub: `unimplemented!()` until the companion extension lands.
#[allow(dead_code)]
pub(crate) fn snapshot(
    _modules: &[Atom],
    _mode: CoverageMode,
) -> Result<CoverageSnapshot, CoverLiveError> {
    unimplemented!("rizer-cover-live chunk B: form-patch snapshot path")
}

/// Remove form-patch instrumentation from the given modules.
///
/// Reloads the original (non-instrumented) module code.
/// Chunk-B stub: `unimplemented!()` until the companion extension lands.
#[allow(dead_code)]
pub(crate) fn uncover(_modules: &[Atom]) -> Result<(), CoverLiveError> {
    unimplemented!("rizer-cover-live chunk B: form-patch uncover path")
}
