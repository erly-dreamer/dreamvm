//! Path selection logic for `rizer-cover-live`.
//!
//! `CoverPath::Auto` resolves at `begin()` via [`resolve_path`] according
//! to the 6-step rules in `docs/crates/rizer-cover-live.md`.
//!
//! In chunk A, anything that resolves to `FormPatch` returns
//! `Err(CoverLiveError::FormPatchDeferred)`. The `FormPatchDeferred` variant
//! is the explicit chunk-A gating mechanism; chunk B removes it.

use crate::error::CoverLiveError;
use crate::types::{CoverPath, CoverageMode};

/// Resolve an explicit or auto path given:
/// - `requested`: what the consumer asked for.
/// - `coverage_support`: whether `code:coverage_support()` returned `true`
///   on the peer (only relevant for `Auto`; callers should probe before
///   calling this for `Auto`, and may pass `false` if they skip the probe).
/// - `mode`: the coverage mode the consumer requested.
///
/// Follows the 6-step rules from the scope doc:
///
/// 1. `Auto` + `coverage_support = true` + mode in {Function, FunctionCounters,
///    Line, LineCounters} -> prefer **Native**.
/// 2. `Auto` (or resolved `Native`) + mode is `Line` / `LineCounters` ->
///    `Native` (no per-module line-coverage check here; that gate is at
///    snapshot time per the "best-effort" semantics).
/// 3. `Auto` + mode is `Branch` -> **FormPatch** (deferred in chunk A).
/// 4. `Auto` + mode is `Line` / `LineCounters` + Elixir modules detected ->
///    **FormPatch** (deferred in chunk A; detection is caller responsibility).
/// 5. FormPatch path + `companion_required_for_form_patch = true` + companion
///    absent -> `CompanionRequired` (surfaced by caller, not here).
/// 6. Neither path viable -> `CoverModeUnsupported`.
///
/// Explicit `Native` / `FormPatch` bypass the auto logic entirely:
/// - Explicit `Native` with `coverage_support = false` -> `CoverNotAvailable`.
/// - Explicit `Native` with `mode = Branch` -> `CoverModeUnsupported`.
/// - Explicit `FormPatch` -> `FormPatchDeferred` (chunk A).
///
/// Returns the resolved `CoverPath` (`Native` or `FormPatch`); `Auto` is
/// never returned.
pub fn resolve_path(
    requested: CoverPath,
    coverage_support: bool,
    mode: CoverageMode,
) -> Result<CoverPath, CoverLiveError> {
    match requested {
        CoverPath::Native => resolve_explicit_native(coverage_support, mode),
        CoverPath::FormPatch => Err(CoverLiveError::FormPatchDeferred {
            reason: "rizer-cover-live chunk B: form-patch path not yet implemented",
        }),
        CoverPath::Auto => resolve_auto(coverage_support, mode),
    }
}

fn resolve_explicit_native(
    coverage_support: bool,
    mode: CoverageMode,
) -> Result<CoverPath, CoverLiveError> {
    if !coverage_support {
        return Err(CoverLiveError::CoverNotAvailable {
            reason: "peer reported code:coverage_support() = false".to_owned(),
        });
    }
    // Branch has no native hook.
    if mode == CoverageMode::Branch {
        return Err(CoverLiveError::CoverModeUnsupported {
            mode,
            path: CoverPath::Native,
        });
    }
    Ok(CoverPath::Native)
}

fn resolve_auto(coverage_support: bool, mode: CoverageMode) -> Result<CoverPath, CoverLiveError> {
    // Step 3: Branch is always form-patch.
    if mode == CoverageMode::Branch {
        return Err(CoverLiveError::FormPatchDeferred {
            reason: "rizer-cover-live chunk B: Branch mode requires form-patch path",
        });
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
        // Step 2 (chunk B deferred): per-module [line_coverage] check for
        // Line/LineCounters would go here. In chunk A, modules not compiled
        // with [line_coverage] produce empty native data (best-effort) rather
        // than falling back to form-patch. Chunk B implements the fallback;
        // see docs/crates/rizer-cover-live.md "Path selection logic" note.
        return Ok(CoverPath::Native);
    }

    // Step 4: coverage_support = false, mode is Line/LineCounters -> FormPatch.
    if matches!(mode, CoverageMode::Line | CoverageMode::LineCounters) {
        return Err(CoverLiveError::FormPatchDeferred {
            reason: "rizer-cover-live chunk B: Auto resolved to form-patch for line coverage on OTP < 27",
        });
    }

    // Step 6: no viable path.
    Err(CoverLiveError::CoverModeUnsupported {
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
    use crate::error::CoverLiveError;
    use crate::types::{CoverPath, CoverageMode};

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
            Err(CoverLiveError::CoverNotAvailable { .. })
        ));
    }

    #[test]
    fn explicit_native_branch_mode() {
        let result = resolve_path(CoverPath::Native, true, CoverageMode::Branch);
        assert!(matches!(
            result,
            Err(CoverLiveError::CoverModeUnsupported {
                mode: CoverageMode::Branch,
                path: CoverPath::Native,
            })
        ));
    }

    // ---- Explicit FormPatch ----

    #[test]
    fn explicit_form_patch_is_deferred() {
        let result = resolve_path(CoverPath::FormPatch, true, CoverageMode::Function);
        assert!(matches!(
            result,
            Err(CoverLiveError::FormPatchDeferred { .. })
        ));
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
    fn auto_branch_deferred() {
        let result = resolve_path(CoverPath::Auto, true, CoverageMode::Branch);
        assert!(matches!(
            result,
            Err(CoverLiveError::FormPatchDeferred { .. })
        ));
    }

    #[test]
    fn auto_no_coverage_support_line_deferred() {
        // OTP < 27: coverage_support = false, mode = Line -> form-patch (deferred)
        let result = resolve_path(CoverPath::Auto, false, CoverageMode::Line);
        assert!(matches!(
            result,
            Err(CoverLiveError::FormPatchDeferred { .. })
        ));
    }

    #[test]
    fn auto_no_coverage_support_function_unsupported() {
        // coverage_support = false + Function mode -> no viable path.
        let result = resolve_path(CoverPath::Auto, false, CoverageMode::Function);
        assert!(matches!(
            result,
            Err(CoverLiveError::CoverModeUnsupported { .. })
        ));
    }
}
