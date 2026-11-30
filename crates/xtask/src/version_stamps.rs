//! `check-version-stamps` -- the version-consistency gate (ADR 0039,
//! dreamvm mirror of erly's `check-version-stamps`).
//!
//! Asserts that every committed oracle / provenance TOML's `otp_version`
//! stamp agrees with the `mise.toml`-pinned Erlang version. This is the
//! structural-DRY check that turns silent version drift (the cause of the
//! 29.0.1 -> 29.0.5 r4 RELEASES "divergence" and the large manual sweep)
//! into a preflight failure: bump the pin, regenerate, and this lists
//! exactly which stamps are stale. The `PINNED_OTP/ERTS_VERSION` constants
//! in `dreamvm_host_runtime::config_pins` are covered separately by the `pinned_version_drift`
//! test, which cross-checks them against the discovered OTP install.

use std::fs;
use std::path::Path;

use crate::oracle::read_pinned_otp_version;
use crate::workspace::workspace_root;

pub fn check() -> Result<(), String> {
    let root = workspace_root()?;
    let pinned = read_pinned_otp_version(&root)?;
    check_matrix_agreement(&root, &pinned)?;
    let mut mismatches: Vec<(std::path::PathBuf, String)> = Vec::new();
    let mut check_file = |path: &Path| {
        let Ok(text) = fs::read_to_string(path) else {
            return;
        };
        let is_oracle = path.extension().and_then(|e| e.to_str()) == Some("oracle");
        let mut found_stamp = false;
        for (lineno, line) in text.lines().enumerate() {
            if let Some(value) = extract_otp_version(line) {
                found_stamp = true;
                // The stamp is usually the bare version ("29.0.5"), but some
                // oracles record a descriptive provenance string that embeds
                // it ("jiffy 2.0.1 (SHA ...), driven under OTP 29.0.5"). The
                // drift signal is the pinned version being *absent*, so match
                // by substring.
                if !value.contains(&*pinned) {
                    mismatches.push((
                        path.join(format!(":{lineno}")),
                        format!("otp_version = \"{value}\""),
                    ));
                }
                // An oracle records exactly one otp_version stamp; stop after it.
                break;
            }
        }
        if is_oracle && !found_stamp {
            mismatches.push((
                path.to_path_buf(),
                "missing OTP version stamp (expected `%% OTP (mise-pinned canonical): ...`)"
                    .to_string(),
            ));
        }
    };
    for subtree in ["crates", "examples", "acceptance"] {
        walk_stamped_test_files(&root.join(subtree), &mut check_file);
    }
    if mismatches.is_empty() {
        Ok(())
    } else {
        let mut report = format!(
            "oracle/provenance otp_version stamps disagree with the mise.toml \
             pinned Erlang {pinned} (bump them, or run `cargo xtask \
             regen-canonical`):\n",
        );
        for (path, found) in &mismatches {
            report.push_str(&format!("  {} {found}\n", path.display()));
        }
        Err(report)
    }
}

/// Assert `mise.toml` and the corpus coordinates agree with `[canonical]`.
///
/// `otp-matrix.toml` owns the pin and `mise.toml` is a derived view, so the two
/// disagreeing means a bump was applied to one and not the other. The corpus
/// check is the same idea one level out: a corpus stores no version of its own,
/// only a `tag_rule` interpolating `[canonical]`, so the check that matters is
/// that the rule still resolves against the current pin. When it does not, the
/// recorded commit belongs to a different release than the toolchain — exactly
/// the drift the manifest exists to prevent.
fn check_matrix_agreement(root: &Path, mise_pinned: &str) -> Result<(), String> {
    let matrix = crate::otp_matrix::OtpMatrix::load(root)?;

    if matrix.erlang != mise_pinned {
        return Err(format!(
            "otp-matrix.toml [canonical] erlang = \"{}\" but mise.toml pins \"{mise_pinned}\".\n\
             [canonical] is the source of truth and mise.toml is its derived view; edit \
             [canonical], then mirror it into mise.toml.",
            matrix.erlang
        ));
    }

    let mut stale = Vec::new();
    for corpus in &matrix.corpora {
        let resolved = matrix.resolve_tag(corpus)?;
        if resolved == corpus.tag_rule {
            stale.push(format!(
                "  {}: tag_rule \"{}\" interpolates no [canonical] version, so it cannot track \
                 the pin",
                corpus.name, corpus.tag_rule
            ));
            continue;
        }
        // The recorded tag is what `commit` was resolved from. Re-deriving the
        // rule against the *current* `[canonical]` and comparing is what makes
        // staleness detectable offline: a bumped pin whose corpus was never
        // refreshed still carries the previous release's tag and commit, and
        // pairing new tools with an old corpus is exactly the drift this
        // manifest exists to prevent. Checking that the tag merely *contains*
        // the version would not catch it, because the derived tag updates with
        // the pin while the recorded commit does not.
        if resolved != corpus.tag {
            stale.push(format!(
                "  {}: recorded tag \"{}\" (commit {}) but [canonical] now derives \"{resolved}\"",
                corpus.name, corpus.tag, corpus.commit
            ));
        }
    }

    if stale.is_empty() {
        return Ok(());
    }
    Err(format!(
        "otp-matrix.toml corpus coordinates disagree with [canonical]:\n{}\n\
         run `cargo xtask upstream-corpus refresh` to re-resolve the tags and record the new \
         commits.",
        stale.join("\n")
    ))
}

/// Extract the recorded OTP version from one line, whether it is the
/// structured TOML field (`otp_version = "29.0.5"`, dreamvm's oracle
/// convention), the TOML provenance comment (`# OTP ... 29.0.5`), or
/// the Erlang oracle comment (`%% OTP ... 29.0.5`). Returns the
/// version so it can be compared to the pin.
fn extract_otp_version(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    // Field form: `otp_version = "29.0.5"` (dreamvm's oracle convention).
    if let Some(rest) = trimmed
        .strip_prefix("otp_version")
        .map(str::trim_start)
        .and_then(|s| s.strip_prefix('='))
        .map(str::trim_start)
        .and_then(|s| s.strip_prefix('"'))
    {
        return rest.split('"').next().map(str::to_string);
    }
    // Comment form: `# OTP (mise-pinned canonical): 29.1.2` or `%% OTP (mise-pinned canonical): 29.1.2`
    // and close patch-version variants -- the trailing patch version token after the last colon.
    // Bare major prose comments like `# OTP release: 28` have no `.` and are not canonical pin stamps.
    let comment_rest = trimmed
        .strip_prefix("# OTP")
        .or_else(|| trimmed.strip_prefix("%% OTP"))?;
    let version = comment_rest.rsplit(':').next()?.trim();
    (!version.is_empty()
        && version.contains('.')
        && version.chars().all(|c| c.is_ascii_digit() || c == '.'))
    .then(|| version.to_string())
}

fn walk_stamped_test_files(dir: &Path, cb: &mut dyn FnMut(&Path)) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_stamped_test_files(&path, cb);
        } else if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            let looks_like_test_data = path
                .components()
                .any(|c| matches!(c.as_os_str().to_str(), Some("tests") | Some("fixtures")));
            if looks_like_test_data && (name.ends_with(".toml") || name.ends_with(".oracle")) {
                cb(&path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_field_form() {
        assert_eq!(
            extract_otp_version("otp_version = \"29.0.5\""),
            Some("29.0.5".to_string())
        );
    }

    #[test]
    fn extracts_hash_comment_form() {
        assert_eq!(
            extract_otp_version("# OTP (mise-pinned canonical): 29.0.5"),
            Some("29.0.5".to_string())
        );
    }

    #[test]
    fn extracts_erlang_comment_form() {
        assert_eq!(
            extract_otp_version("%% OTP (mise-pinned canonical): 29.0.5"),
            Some("29.0.5".to_string())
        );
    }
}
