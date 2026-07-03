//! `cargo xtask check-shim-callers` -- enforce the `_shim` call-site rule.
//!
//! ## Background
//!
//! Every `#[bif(...)]` invocation generates three callables:
//!
//! - `bif_X_inner` -- the user's original body; intended for unit tests and
//!   intra-crate cross-BIF chaining.
//! - `bif_X_shim`  -- the registry adapter (`&[Term] -> Result<NativeOutcome, Exception>`);
//!   intended for `BIF_REGISTRY` / `PROCESS_BIF_REGISTRY` field initialisers only.
//! - `bif_X_bif`   -- the per-pool monomorphized wrapper; intended for pool /
//!   JIT dispatch paths only.
//!
//! The pitfall: a BIF author sees `bif_X_shim` in scope and calls it directly
//! from another BIF body (e.g. for cross-BIF chaining). That bypasses reduction
//! accounting and couples code through the registry adapter unnecessarily.
//! The correct pattern is to call `bif_X_inner` instead.
//!
//! ## What this check does
//!
//! Walks every `.rs` file under `crates/` (excluding the macro crate and test
//! files) and looks for source lines that contain a *direct call* to a BIF shim
//! -- i.e., `bif_<name>_shim(` -- where the occurrence is not inside a
//! `BIF_REGISTRY` or `PROCESS_BIF_REGISTRY` struct-field initialiser (`func: ...`).
//!
//! ## Heuristic
//!
//! A line is a violation if all of the following are true:
//!
//! 1. It matches `bif_[a-z0-9_]+_shim(` (a call expression, not a path used
//!    as a function-pointer value).
//! 2. It does not contain `func:` on the same line (the registry initialiser
//!    field pattern is `func: bif_X_shim,`).
//! 3. It is not a comment line (starts with `//` after trimming).
//! 4. The file is not inside `dreamvm-bif-macro` or a `tests/` directory.
//!
//! This heuristic is intentionally conservative: it catches the known failure
//! mode (calling a shim from a BIF body) while excluding the only legitimate
//! uses (registry field initialisers). New legitimate patterns can be whitelisted
//! by adding `func:` to the struct field (the standard registry shape) or by
//! adding an explicit `// check-shim-callers: ok` annotation on the call line.
//!
//! ## Output
//!
//! On success: a one-line summary.
//! On failure: each violation as `file:line: direct call to bif_X_shim (use _inner for cross-BIF chaining)`.
//!
//! ## Wired into `just gate`
//!
//! `cargo xtask check-shim-callers` is run as part of `just gate` so
//! violations are caught before commits land.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Entry point for `cargo xtask check-shim-callers`.
pub fn cmd_check_shim_callers() -> Result<(), String> {
    let workspace_root = workspace_root()?;
    let crates_dir = workspace_root.join("crates");

    // Find candidate files using rg: any .rs file containing `_shim(`.
    // We use the BIF-shim pattern `bif_` prefix to avoid false positives from
    // other shim functions in the codebase (JIT shims, OTP shims, etc.).
    let candidate_files = find_candidate_files(&crates_dir)?;

    let mut violations: Vec<String> = Vec::new();

    for file_path in &candidate_files {
        // Skip the proc-macro crate: it generates shim names but never calls them.
        // Skip the xtask crate: it is build tooling whose test fixtures contain
        // shim name strings in raw string literals (not real BIF calls).
        if file_path
            .components()
            .any(|c| c.as_os_str() == "dreamvm-bif-macro" || c.as_os_str() == "xtask")
        {
            continue;
        }
        // Skip test directories.
        if file_path.components().any(|c| c.as_os_str() == "tests") {
            continue;
        }

        let source = std::fs::read_to_string(file_path)
            .map_err(|e| format!("could not read {}: {e}", file_path.display()))?;

        for (line_no, line) in source.lines().enumerate() {
            if let Some(violation) = check_line(line) {
                violations.push(format!(
                    "{}:{}: direct call to {} (use _inner for cross-BIF chaining, \
                     or _shim only in BIF_REGISTRY / PROCESS_BIF_REGISTRY field initialisers)",
                    file_path.display(),
                    line_no + 1,
                    violation
                ));
            }
        }
    }

    if violations.is_empty() {
        eprintln!(
            "check-shim-callers: ok (no direct bif_*_shim calls outside registry declarations)"
        );
        Ok(())
    } else {
        for v in &violations {
            eprintln!("{v}");
        }
        Err(format!(
            "{} shim caller violation(s) detected",
            violations.len()
        ))
    }
}

/// Check a single source line for a shim call violation.
///
/// Returns `Some(shim_name)` if the line is a violation, `None` if clean.
///
/// A line is a violation when it:
/// 1. Contains `bif_<name>_shim(` (call expression).
/// 2. Does not contain `func:` (registry field initialiser).
/// 3. Is not a comment line.
/// 4. Does not carry `// check-shim-callers: ok` (explicit opt-out).
///
/// The function is intentionally `pub(crate)` so tests can call it directly.
pub(crate) fn check_line(line: &str) -> Option<String> {
    let trimmed = line.trim();

    // Skip comment lines.
    if trimmed.starts_with("//") {
        return None;
    }

    // Explicit opt-out annotation (rare intentional callers can silence the
    // lint without restructuring, though `_inner` is always the better path).
    if line.contains("// check-shim-callers: ok") {
        return None;
    }

    // Must contain a BIF shim call expression: `bif_<name>_shim(`.
    // The `(` distinguishes a call from a function-pointer use like `func: bif_X_shim,`.
    if !line.contains("_shim(") {
        return None;
    }

    // Suppress registry field initialisers: `func: bif_X_shim` (no `(`
    // immediately after the shim name in the field position, but we already
    // required `_shim(` above, so this is the case where `func:` appears on
    // the same line).
    if line.contains("func:") {
        return None;
    }

    // Suppress function definitions: `fn bif_X_shim(` / `pub fn bif_X_shim(`
    // etc.  Definitions contain `_shim(` in the signature but are not calls.
    if trimmed.contains("fn bif_") && trimmed.contains("_shim(") {
        return None;
    }

    // Extract the shim name for the error message.
    // Walk the line to find `bif_` followed by `_shim(`.
    let shim_name = extract_shim_name(line)?;

    // Verify the shim name follows the BIF naming convention:
    // starts with `bif_` and ends with `_shim`.  This rules out
    // unrelated identifiers like `declare_shim(` in the JIT crate.
    if !shim_name.starts_with("bif_") || !shim_name.ends_with("_shim") {
        return None;
    }

    Some(shim_name)
}

/// Extract the first `bif_<name>_shim` identifier followed immediately by `(`
/// from `line`.  Returns `None` if no such identifier is found.
pub(crate) fn extract_shim_name(line: &str) -> Option<String> {
    // Walk the line byte-by-byte looking for `bif_`.
    let bytes = line.as_bytes();
    let mut pos = 0;

    while pos + 4 < bytes.len() {
        if &bytes[pos..pos + 4] == b"bif_" {
            // Collect the full identifier (alphanumeric + underscore).
            let ident_start = pos;
            let mut end = pos + 4;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            let ident = &line[ident_start..end];

            // Check for `_shim` suffix followed by `(`.
            if ident.ends_with("_shim") && end < bytes.len() && bytes[end] == b'(' {
                return Some(ident.to_string());
            }
        }
        pos += 1;
    }

    None
}

/// Locate the workspace root by searching upward from the xtask manifest.
fn workspace_root() -> Result<PathBuf, String> {
    let xtask_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    xtask_dir
        .ancestors()
        .find(|p| p.join("Cargo.toml").is_file() && p.join("crates").is_dir())
        .ok_or_else(|| "could not locate workspace root from xtask CARGO_MANIFEST_DIR".to_string())
        .map(|p| p.to_path_buf())
}

/// Run `rg -l 'bif_.*_shim\('` in `dir` to find candidate `.rs` files.
///
/// Returns a sorted, deduplicated list of absolute paths. Returns `Err` if
/// `rg` is not on PATH.
fn find_candidate_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let output = Command::new("rg")
        .args([
            "--files-with-matches",
            r"bif_[a-z0-9_]+_shim\(",
            dir.to_str().unwrap_or("."),
            "--glob",
            "*.rs",
        ])
        .output()
        .map_err(|e| {
            format!(
                "could not spawn rg -- is ripgrep installed? (error: {e}). \
                 check-shim-callers requires rg on PATH."
            )
        })?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut paths: Vec<PathBuf> = stdout
        .lines()
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .collect();
    paths.sort();
    paths.dedup();
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // check_line: legitimate lines that must NOT trigger
    // -----------------------------------------------------------------------

    /// Registry field initialisers (`func: bif_X_shim,`) are not violations.
    #[test]
    fn check_line_registry_field_not_a_violation() {
        let line = "        func: bif_verify_5_shim,";
        assert!(
            check_line(line).is_none(),
            "registry field should not be a violation: {line:?}"
        );
    }

    /// Registry field with call-like appearance but `func:` present -- clean.
    #[test]
    fn check_line_registry_field_with_func_key_not_violation() {
        let line = "    func: bif_hash_2_shim, // the hash BIF";
        assert!(
            check_line(line).is_none(),
            "registry field with comment should not be a violation: {line:?}"
        );
    }

    /// Comment lines starting with `//` are never violations.
    #[test]
    fn check_line_comment_line_not_a_violation() {
        let line = "    // bif_verify_5_shim(&args) is the old pattern, replaced by _inner";
        assert!(
            check_line(line).is_none(),
            "comment line should not be a violation: {line:?}"
        );
    }

    /// Lines with the `// check-shim-callers: ok` opt-out are not violations.
    #[test]
    fn check_line_opt_out_annotation_not_a_violation() {
        let line = "    result = bif_foo_shim(&args); // check-shim-callers: ok";
        assert!(
            check_line(line).is_none(),
            "opt-out annotation should suppress the lint: {line:?}"
        );
    }

    /// Lines containing `_shim(` but without the `bif_` prefix are not violations.
    /// Example: `declare_shim(jit_module, "shim_move_x_x", &sig)?`
    #[test]
    fn check_line_non_bif_shim_not_a_violation() {
        let line = r#"        move_x_x: declare_shim(jit_module, "shim_move_x_x", &sig)?,"#;
        assert!(
            check_line(line).is_none(),
            "non-bif _shim( should not be a violation: {line:?}"
        );
    }

    /// `is_otp_shim_invocation()` -- function name containing `shim` but not
    /// `bif_*_shim` pattern.
    #[test]
    fn check_line_otp_shim_invocation_not_a_violation() {
        let line = "    if is_otp_shim_invocation() {";
        assert!(
            check_line(line).is_none(),
            "otp_shim_invocation should not be flagged: {line:?}"
        );
    }

    // -----------------------------------------------------------------------
    // check_line: real violations that MUST trigger
    // -----------------------------------------------------------------------

    /// The canonical violation pattern: calling bif_X_shim directly in a BIF body.
    #[test]
    fn check_line_direct_call_is_violation() {
        let line = "    match crate::pubkey::bif_verify_5_shim(&args) {";
        let result = check_line(line);
        assert!(
            result.is_some(),
            "direct shim call should be a violation: {line:?}"
        );
        assert_eq!(
            result.unwrap(),
            "bif_verify_5_shim",
            "shim name should be extracted correctly"
        );
    }

    /// Direct call with no surrounding context.
    #[test]
    fn check_line_bare_direct_call_is_violation() {
        let line = "        bif_hash_2_shim(&[a, b])";
        let result = check_line(line);
        assert!(
            result.is_some(),
            "bare direct shim call should be a violation: {line:?}"
        );
        assert_eq!(result.unwrap(), "bif_hash_2_shim");
    }

    /// A shim name used as a function value but with an immediate call (`()`).
    #[test]
    fn check_line_immediate_call_is_violation() {
        let line = "    let r = bif_self_shim(&[]);";
        let result = check_line(line);
        assert!(
            result.is_some(),
            "immediate call should be a violation: {line:?}"
        );
    }

    // -----------------------------------------------------------------------
    // extract_shim_name
    // -----------------------------------------------------------------------

    /// The extractor finds the correct identifier in a typical violation line.
    #[test]
    fn extract_shim_name_finds_correct_ident() {
        let line = "    match crate::pubkey::bif_verify_5_shim(&args) {";
        assert_eq!(
            extract_shim_name(line),
            Some("bif_verify_5_shim".to_string())
        );
    }

    /// No `bif_*_shim(` on the line returns None.
    #[test]
    fn extract_shim_name_absent_returns_none() {
        let line = "    let x = bif_verify_5_inner(a, b, c, d, e);";
        assert_eq!(extract_shim_name(line), None);
    }

    /// `func: bif_X_shim,` -- the shim name is present but not followed by `(`.
    #[test]
    fn extract_shim_name_registry_field_returns_none() {
        let line = "        func: bif_hash_2_shim,";
        assert_eq!(extract_shim_name(line), None);
    }

    // -----------------------------------------------------------------------
    // Integration: mock source trees
    // -----------------------------------------------------------------------

    /// A mock source tree with no violations passes.
    #[test]
    fn mock_source_tree_clean_passes() {
        let sources: &[&str] = &[
            // Registry declaration -- clean.
            r#"
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry { module: "crypto", function: "hash", arity: 2, cost: 10, func: bif_hash_2_shim },
    BifEntry { module: "crypto", function: "mac", arity: 4, cost: 20, func: bif_mac_4_shim },
];
"#,
            // Unit test using _inner -- clean.
            r#"
#[cfg(test)]
mod tests {
    use super::*;
    fn my_test() {
        let result = bif_hash_2_inner(algo, data);
        assert!(result.is_ok());
    }
}
"#,
            // Comment reference -- clean.
            r#"
// bif_verify_5_shim(&args) was the old approach; now use bif_verify_5_inner
fn bif_pk_verify_4_inner(msg: Term, ...) -> Result<Term, Exception> {
    bif_verify_5_inner(algo, digest, msg, sig, key)
}
"#,
        ];

        let mut violations = Vec::new();
        for source in sources {
            for (line_no, line) in source.lines().enumerate() {
                if let Some(v) = check_line(line) {
                    violations.push(format!("line {}: {v}", line_no + 1));
                }
            }
        }

        assert!(
            violations.is_empty(),
            "clean mock source tree should have no violations, got: {violations:?}"
        );
    }

    /// A mock source tree with a real violation is caught.
    #[test]
    fn mock_source_tree_violation_caught() {
        let source = r#"
pub fn bif_pk_verify_4_inner(msg: Term, digest_type: Term, signature: Term, key: Term) -> Result<Term, Exception> {
    let args = [algo, digest_type, msg, signature, crypto_key];
    match crate::pubkey::bif_verify_5_shim(&args) {
        Ok(NativeOutcome::Return(t)) => Ok(t),
        Err(e) => Err(e),
    }
}
"#;
        let mut violations: Vec<String> = Vec::new();
        for (line_no, line) in source.lines().enumerate() {
            if let Some(v) = check_line(line) {
                violations.push(format!("line {}: {v}", line_no + 1));
            }
        }

        assert_eq!(
            violations.len(),
            1,
            "should find exactly one violation, got: {violations:?}"
        );
        assert!(
            violations[0].contains("bif_verify_5_shim"),
            "violation should name the shim: {}",
            violations[0]
        );
    }

    /// A mock source tree where the violation is on the same line as `func:` passes.
    /// (Unusual but theoretically possible inline registry declaration.)
    #[test]
    fn mock_source_tree_inline_registry_passes() {
        let source = "    BifEntry { module: \"crypto\", function: \"hash\", arity: 2, func: bif_hash_2_shim, cost: 10 }\n";
        let violations: Vec<_> = source.lines().filter_map(check_line).collect();
        assert!(
            violations.is_empty(),
            "inline registry declaration should not be a violation: {violations:?}"
        );
    }
}
