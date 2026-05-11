//! Project-local fixture-cache infrastructure.
//!
//! The fixture-cache lives at `target/fixture-cache/` inside the workspace
//! root. Because `target/` is already gitignored, nothing extra is needed in
//! `.gitignore`.
//!
//! ## OTP source cache
//!
//! `ensure_otp_cache()` returns the path to a full clone of
//! `https://github.com/erlang/otp.git` inside `target/fixture-cache/otp/`.
//! It clones on first use (full clone, not --depth=1, per the
//! `feedback_full_clones_preferred` memory entry). Subsequent calls return
//! the cached path immediately; the clone is NOT auto-updated on every
//! invocation (fixture regen is rare and silent network activity during
//! regen would be surprising). To pull the latest, run
//! `cargo xtask sync-fixture-cache`.

use std::path::PathBuf;
use std::process::Command;

use super::shared::xtask_dir;

/// Return the workspace root derived from xtask's CARGO_MANIFEST_DIR.
///
/// `crates/xtask` sits at `<workspace>/crates/xtask`, so we walk up two
/// levels.
pub(super) fn workspace_root() -> Result<PathBuf, String> {
    let xtask = xtask_dir();
    xtask
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })
        .map(|p| p.to_path_buf())
}

/// Return the root of the project-local fixture cache (`target/fixture-cache/`).
fn cache_root() -> Result<PathBuf, String> {
    Ok(workspace_root()?.join("target/fixture-cache"))
}

/// Ensure the OTP source tree is available in the fixture cache and return its
/// path.
///
/// On first call the OTP GitHub repo is cloned into
/// `target/fixture-cache/otp/` (full clone). On subsequent calls the existing
/// clone is returned immediately without a network round-trip.
///
/// To update the clone to its current remote HEAD, run
/// `cargo xtask sync-fixture-cache`.
pub(super) fn ensure_otp_cache() -> Result<PathBuf, String> {
    let otp_cache = cache_root()?.join("otp");

    if otp_cache.join(".git").exists() {
        return Ok(otp_cache);
    }

    eprintln!(
        "fixture-cache: OTP source not found at {}",
        otp_cache.display()
    );
    eprintln!("fixture-cache: cloning https://github.com/erlang/otp.git (full clone, one-time)");
    eprintln!("fixture-cache: this may take a few minutes ...");

    let parent = otp_cache.parent().ok_or_else(|| {
        format!(
            "could not determine parent of cache dir {}",
            otp_cache.display()
        )
    })?;

    std::fs::create_dir_all(parent)
        .map_err(|e| format!("creating cache dir {}: {e}", parent.display()))?;

    let status = Command::new("git")
        .args([
            "clone",
            "https://github.com/erlang/otp.git",
            otp_cache
                .to_str()
                .ok_or_else(|| "OTP cache path is not valid UTF-8".to_string())?,
        ])
        .status()
        .map_err(|e| format!("spawning git clone: {e}"))?;

    if !status.success() {
        return Err(format!(
            "git clone of erlang/otp failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }

    eprintln!("fixture-cache: clone complete at {}", otp_cache.display());
    Ok(otp_cache)
}

/// Pull the latest changes for the OTP cache clone.
///
/// Called by `cargo xtask sync-fixture-cache`. Clones first if the cache is
/// missing; fetches and fast-forwards the default branch if present.
pub fn sync_fixture_cache() -> Result<(), String> {
    let otp_cache = cache_root()?.join("otp");

    if !otp_cache.join(".git").exists() {
        eprintln!("fixture-cache: no existing clone found; performing initial clone");
        ensure_otp_cache()?;
        return Ok(());
    }

    eprintln!(
        "fixture-cache: pulling OTP cache at {} ...",
        otp_cache.display()
    );

    let status = Command::new("git")
        .arg("-C")
        .arg(&otp_cache)
        .args(["pull", "--ff-only"])
        .status()
        .map_err(|e| format!("spawning git pull: {e}"))?;

    if !status.success() {
        return Err(format!(
            "git pull --ff-only in {} failed (exit {}); \
             resolve any divergence manually and retry",
            otp_cache.display(),
            status.code().unwrap_or(-1)
        ));
    }

    eprintln!("fixture-cache: OTP cache up to date");
    Ok(())
}
