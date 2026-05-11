//! Behaviours fixtures (rizer-behaviours real-fixture corpus)
//!
//! Copies OTP-installed `gen_server.beam` and `supervisor.beam` from the
//! active OTP stdlib ebin into `crates/rizer-behaviours/tests/fixtures/`,
//! then compiles the hand-written Erlang sources from
//! `tests/fixtures/sources/` (using `erlc +debug_info`) into the same
//! destination directory.
//!
//! Hand-written sources (`gen_server_callbacks.erl`, `minimal_gen_server.erl`,
//! and `incomplete_gen_server.erl`) are committed under
//! `crates/rizer-behaviours/tests/fixtures/sources/` and are not overwritten
//! by this command; only the compiled `.beam` outputs are regenerated.
//!
//! `gen_server_callbacks.erl` is a stripped-down behaviour module declaring
//! the same 9 callbacks and 6-entry optional set as OTP 28 gen_server.erl.
//! It exists because the full OTP 28 gen_server.beam contains
//! `fun Mod:F/A` (variable-module fun reference) expressions that
//! rizer-erl-ast does not yet decode (Expr::LocalFun.module is
//! Option<Atom>, not Option<Box<Expr>>). The callbacks-only fixture lets
//! rizer-behaviours' surface-extraction tests run end-to-end against a real
//! .beam without requiring an rizer-erl-ast extension.

use std::fs;
use std::path::Path;
use std::process::Command;

use super::shared::{otp_release, xtask_dir};

/// Copy OTP stdlib .beam files into the fixtures directory and compile the
/// hand-written Erlang source fixtures.
///
/// Requires OTP (`erl`, `erlc`) on `PATH` (pinned via `mise.toml`).
pub fn gen_behaviours_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join("crates/rizer-behaviours/tests/fixtures");
    let sources_dir = fixtures_dest.join("sources");

    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;

    // --- 1. Resolve OTP stdlib ebin directory via `erl`. ---
    let stdlib_dir = resolve_stdlib_ebin()?;

    // --- 2. Copy gen_server.beam and supervisor.beam. ---
    let otp_beams = ["gen_server.beam", "supervisor.beam"];
    for name in &otp_beams {
        let src = stdlib_dir.join(name);
        let dest = fixtures_dest.join(name);
        let bytes = fs::read(&src).map_err(|e| format!("reading {}: {e}", src.display()))?;
        fs::write(&dest, &bytes).map_err(|e| format!("writing {}: {e}", dest.display()))?;
        eprintln!("copied {} -> {}", src.display(), dest.display());
    }

    // --- 3. Compile hand-written Erlang source fixtures. ---
    let hand_sources = [
        "gen_server_callbacks.erl",
        "minimal_gen_server.erl",
        "incomplete_gen_server.erl",
    ];
    for src_name in &hand_sources {
        let src = sources_dir.join(src_name);
        if !src.exists() {
            return Err(format!(
                "hand-written source not found: {}; it should be committed under \
                 crates/rizer-behaviours/tests/fixtures/sources/",
                src.display()
            ));
        }
        compile_with_debug_info(&src, &fixtures_dest)?;
        eprintln!(
            "compiled {} -> {}",
            src.display(),
            fixtures_dest
                .join(src_name.replace(".erl", ".beam"))
                .display()
        );
    }

    eprintln!(
        "gen-behaviours-fixtures: wrote fixtures to {} (OTP {release})",
        fixtures_dest.display()
    );
    Ok(())
}

/// Compile a single Erlang source file with `+debug_info` into `dest_dir`.
fn compile_with_debug_info(src: &Path, dest_dir: &Path) -> Result<(), String> {
    let status = Command::new("erlc")
        .arg("+debug_info")
        .arg("-W0")
        .arg("-o")
        .arg(dest_dir)
        .arg(src)
        .status()
        .map_err(|e| format!("spawning erlc: {e}"))?;

    if !status.success() {
        return Err(format!(
            "erlc +debug_info {} failed (exit {})",
            src.display(),
            status.code().unwrap_or(-1)
        ));
    }
    Ok(())
}

/// Ask `erl` for `code:lib_dir(stdlib)` and return the path to its `ebin/`
/// subdirectory.
fn resolve_stdlib_ebin() -> Result<std::path::PathBuf, String> {
    let out = Command::new("erl")
        .args([
            "-noshell",
            "-eval",
            "io:format(\"~s~n\", [code:lib_dir(stdlib)]), init:stop().",
        ])
        .output()
        .map_err(|e| format!("spawning erl: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("erl exited non-zero: {}", stderr.trim()));
    }

    let stdout = String::from_utf8(out.stdout).map_err(|e| format!("erl output not UTF-8: {e}"))?;
    let lib_dir = stdout.trim().to_string();
    if lib_dir.is_empty() {
        return Err("erl returned empty stdlib lib_dir".to_string());
    }
    let ebin = std::path::PathBuf::from(lib_dir).join("ebin");
    if !ebin.exists() {
        return Err(format!("stdlib ebin not found at {}", ebin.display()));
    }
    Ok(ebin)
}
