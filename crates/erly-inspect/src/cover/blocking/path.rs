//! Path selection for `erly_inspect::cover::blocking`.
//!
//! [`CoverPath::Auto`] resolves at `begin()` via [`resolve_path`]: it probes
//! `code:coverage_support/0` on the peer and picks `Native` when supported and
//! the requested mode allows, otherwise `FormPatch`. Both paths are
//! operational for `Function`, `FunctionCounters`, `Line`, and `LineCounters`
//! modes; `Branch` resolves to `FormPatch` (the native path has no branch
//! hook).

use crate::cover::blocking::error::CoverClientError;
use crate::cover::blocking::types::{CoverPath, CoverageMode};

/// Resolve an explicit or auto path given:
/// - `requested`: what the caller asked for.
/// - `coverage_support`: whether `code:coverage_support()` returned `true`
///   on the peer (only relevant for `Auto`; callers should probe before
///   calling this for `Auto`, and may pass `false` if they skip the probe).
/// - `mode`: the coverage mode the caller requested.
///
/// Resolution rules:
///
/// 1. `Auto` + `coverage_support = true` + mode in {Function, FunctionCounters,
///    Line, LineCounters} -> prefer **Native**.
/// 2. `Auto` (or resolved `Native`) + mode is `Line` / `LineCounters` ->
///    `Native` (no per-module line-coverage check here; that gate is at
///    snapshot time per the best-effort semantics).
/// 3. `Auto` + mode is `Branch` -> **FormPatch**.
/// 4. `Auto` + mode is `Line` / `LineCounters` + coverage_support = false ->
///    **FormPatch** (EveryLine instrumentation handles per-line bumps).
/// 5. FormPatch path + `companion_required_for_form_patch = true` + companion
///    absent -> `CompanionRequired` (surfaced by caller, not here).
/// 6. Neither path viable -> `CoverModeUnsupported`.
///
/// Explicit `Native` / `FormPatch` bypass the auto logic entirely:
/// - Explicit `Native` with `coverage_support = false` -> `CoverNotAvailable`.
/// - Explicit `Native` with `mode = Branch` -> `CoverModeUnsupported`.
/// - Explicit `FormPatch` with any mode -> `Ok(FormPatch)`.
///
/// Returns the resolved `CoverPath` (`Native` or `FormPatch`); `Auto` is
/// never returned.
pub fn resolve_path(
    requested: CoverPath,
    coverage_support: bool,
    mode: CoverageMode,
) -> Result<CoverPath, CoverClientError> {
    match requested {
        CoverPath::Native => resolve_explicit_native(coverage_support, mode),
        CoverPath::FormPatch => Ok(CoverPath::FormPatch),
        CoverPath::Auto => resolve_auto(coverage_support, mode),
    }
}

fn resolve_explicit_native(
    coverage_support: bool,
    mode: CoverageMode,
) -> Result<CoverPath, CoverClientError> {
    if !coverage_support {
        return Err(CoverClientError::CoverNotAvailable {
            reason: "peer reported code:coverage_support() = false".to_owned(),
        });
    }
    // Branch has no native hook.
    if mode == CoverageMode::Branch {
        return Err(CoverClientError::CoverModeUnsupported {
            mode,
            path: CoverPath::Native,
        });
    }
    Ok(CoverPath::Native)
}

fn resolve_auto(coverage_support: bool, mode: CoverageMode) -> Result<CoverPath, CoverClientError> {
    // Step 3: Branch is always form-patch.
    if mode == CoverageMode::Branch {
        return Ok(CoverPath::FormPatch);
    }

    // Step 1: native path viable for Function, FunctionCounters, Line,
    // LineCounters when coverage_support = true.
    if coverage_support
        && matches!(
            mode,
            CoverageMode::Function
                | CoverageMode::FunctionCounters
                | CoverageMode::Line
                | CoverageMode::LineCounters
        )
    {
        // Step 2 (deferred): per-module [line_coverage] check for
        // Line/LineCounters would go here. In chunk A/B, modules not compiled
        // with [line_coverage] produce empty native data (best-effort) rather
        // than falling back to form-patch. Chunk-B-followup implements the
        // per-module fallback; see `erly-inspect` module docs ("Path
        // selection logic").
        return Ok(CoverPath::Native);
    }

    // Step 4: coverage_support = false, mode is Line/LineCounters -> FormPatch
    // (EveryLine instrumentation is available; companion provides the counter
    // array; form-patch line coverage is fully operational as of chunk-B c2).
    if matches!(mode, CoverageMode::Line | CoverageMode::LineCounters) {
        return Ok(CoverPath::FormPatch);
    }

    // Step 6: no viable path.
    Err(CoverClientError::CoverModeUnsupported {
        mode,
        path: CoverPath::Auto,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cover::blocking::error::CoverClientError;
    use crate::cover::blocking::types::{CoverPath, CoverageMode};

    // ---- Explicit Native ----

    #[test]
    fn explicit_native_support_true_function() {
        let result = resolve_path(CoverPath::Native, true, CoverageMode::Function);
        assert!(matches!(result, Ok(CoverPath::Native)));
    }

    #[test]
    fn explicit_native_support_false() {
        let result = resolve_path(CoverPath::Native, false, CoverageMode::Function);
        assert!(matches!(
            result,
            Err(CoverClientError::CoverNotAvailable { .. })
        ));
    }

    #[test]
    fn explicit_native_branch_mode() {
        let result = resolve_path(CoverPath::Native, true, CoverageMode::Branch);
        assert!(matches!(
            result,
            Err(CoverClientError::CoverModeUnsupported {
                mode: CoverageMode::Branch,
                path: CoverPath::Native,
            })
        ));
    }

    // ---- Explicit FormPatch ----

    #[test]
    fn explicit_form_patch_function_mode_ok() {
        let result = resolve_path(CoverPath::FormPatch, true, CoverageMode::Function);
        assert!(matches!(result, Ok(CoverPath::FormPatch)));
    }

    #[test]
    fn explicit_form_patch_branch_mode_ok() {
        let result = resolve_path(CoverPath::FormPatch, true, CoverageMode::Branch);
        assert!(matches!(result, Ok(CoverPath::FormPatch)));
    }

    #[test]
    fn explicit_form_patch_line_mode_ok() {
        let result = resolve_path(CoverPath::FormPatch, true, CoverageMode::Line);
        assert!(matches!(result, Ok(CoverPath::FormPatch)));
    }

    #[test]
    fn explicit_form_patch_line_counters_mode_ok() {
        let result = resolve_path(CoverPath::FormPatch, true, CoverageMode::LineCounters);
        assert!(matches!(result, Ok(CoverPath::FormPatch)));
    }

    // ---- Auto ----

    #[test]
    fn auto_coverage_support_true_function() {
        let result = resolve_path(CoverPath::Auto, true, CoverageMode::Function);
        assert!(matches!(result, Ok(CoverPath::Native)));
    }

    #[test]
    fn auto_coverage_support_true_function_counters() {
        let result = resolve_path(CoverPath::Auto, true, CoverageMode::FunctionCounters);
        assert!(matches!(result, Ok(CoverPath::Native)));
    }

    #[test]
    fn auto_coverage_support_true_line() {
        let result = resolve_path(CoverPath::Auto, true, CoverageMode::Line);
        assert!(matches!(result, Ok(CoverPath::Native)));
    }

    #[test]
    fn auto_coverage_support_true_line_counters() {
        let result = resolve_path(CoverPath::Auto, true, CoverageMode::LineCounters);
        assert!(matches!(result, Ok(CoverPath::Native)));
    }

    #[test]
    fn auto_branch_resolves_to_form_patch() {
        // Branch has no native hook; Auto always resolves to FormPatch.
        let result = resolve_path(CoverPath::Auto, true, CoverageMode::Branch);
        assert!(matches!(result, Ok(CoverPath::FormPatch)));
    }

    #[test]
    fn auto_no_coverage_support_line_falls_back_to_form_patch() {
        // No native support: coverage_support = false (a peer build without
        // native coverage answers this; a peer without the export errors
        // instead), mode = Line -> FormPatch
        // (EveryLine instrumentation is available).
        let result = resolve_path(CoverPath::Auto, false, CoverageMode::Line);
        assert!(matches!(result, Ok(CoverPath::FormPatch)));
    }

    #[test]
    fn auto_no_coverage_support_function_unsupported() {
        // coverage_support = false + Function mode -> no viable path.
        let result = resolve_path(CoverPath::Auto, false, CoverageMode::Function);
        assert!(matches!(
            result,
            Err(CoverClientError::CoverModeUnsupported { .. })
        ));
    }
}
