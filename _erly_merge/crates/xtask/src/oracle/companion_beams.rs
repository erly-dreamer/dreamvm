//! Companion-beams matrix builder.
//!
//! Compiles `crates/rizer-companion-beams/companion/rizer_companion.erl`
//! against each supported peer-OTP major via the mise-registered `erlc`,
//! writing per-major `.beam` blobs to
//! `crates/rizer-companion-beams/beams/rizer_companion_otp<N>.beam`.
//!
//! `gen` is the rebuild; `check` re-runs `gen` into a temp dir and
//! asserts byte-equality against the committed blobs (drift gate).

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use super::shared::xtask_dir;

const COMPANION_SRC_REL: &str = "../rizer-companion-beams/companion/rizer_companion.erl";
const BEAMS_DIR_REL: &str = "../rizer-companion-beams/beams";

/// Expected wire-protocol version of the companion. Must equal
/// `rizer_companion_beams::COMPANION_PROTOCOL_VSN` and the
/// `-vsn(N)` attribute inside `rizer_companion.erl`. Bumping any of
/// the three is a coordinated change.
const EXPECTED_VSN: u32 = 1;

/// One row of the supported-peer-OTP matrix. Bumping the range is a
/// deliberate stewardship change (see
/// `docs/stewardship/peer-otp-range.md`). The minor/patch segments are
/// the mise alias resolution; only the leading major is load-bearing for
/// the file name.
const MATRIX: &[(u32, &str)] = &[(26, "erlang@26"), (27, "erlang@27"), (28, "erlang@28.3")];

/// Compile `rizer_companion.erl` against every OTP major in the matrix
/// and write the resulting `.beam` files to the committed `beams/`
/// directory.  Idempotent on a clean tree.
pub fn gen_companion_beams() -> Result<(), String> {
    let dir = xtask_dir();
    let src = dir.join(COMPANION_SRC_REL);
    let beams_dir = dir.join(BEAMS_DIR_REL);

    if !src.exists() {
        return Err(format!("companion source not found: {}", src.display()));
    }

    fs::create_dir_all(&beams_dir)
        .map_err(|e| format!("creating beams dir {}: {e}", beams_dir.display()))?;

    for &(major, alias) in MATRIX {
        let outfile = beams_dir.join(format!("rizer_companion_otp{major}.beam"));

        let tmpdir =
            tempfile::tempdir().map_err(|e| format!("OTP {major}: creating temp dir: {e}"))?;

        // Compile the .erl source using this OTP major's erlc via mise.
        let status = Command::new("mise")
            .args([
                "x",
                alias,
                "--",
                "erlc",
                "-W",
                "+deterministic",
                "+debug_info",
                "-o",
                tmpdir.path().to_str().ok_or("non-UTF-8 tmpdir path")?,
                src.to_str().ok_or("non-UTF-8 source path")?,
            ])
            .status()
            .map_err(|e| format!("OTP {major}: failed to spawn mise: {e}"))?;

        if !status.success() {
            return Err(format!(
                "OTP {major}: erlc (alias {alias}) failed (exit {})",
                status.code().unwrap_or(-1)
            ));
        }

        let beam_tmp = tmpdir.path().join("rizer_companion.beam");
        if !beam_tmp.exists() {
            return Err(format!(
                "OTP {major}: erlc did not produce rizer_companion.beam in {}",
                tmpdir.path().display()
            ));
        }

        // Assert the vsn attribute in the compiled .beam matches the expected
        // protocol version (1).
        assert_vsn(&beam_tmp, major, alias)?;

        fs::copy(&beam_tmp, &outfile).map_err(|e| {
            format!(
                "OTP {major}: copying {} -> {}: {e}",
                beam_tmp.display(),
                outfile.display()
            )
        })?;

        eprintln!(
            "gen-companion-beams: OTP {major} ({alias}) -> {}",
            outfile.display()
        );
    }

    Ok(())
}

/// Re-compile every matrix row into a temp dir and byte-compare against
/// the committed `.beam` files.  Fails if any differ.  Also re-asserts the
/// vsn attribute on each generated blob.
pub fn check_companion_beams() -> Result<(), String> {
    let dir = xtask_dir();
    let src = dir.join(COMPANION_SRC_REL);
    let beams_dir = dir.join(BEAMS_DIR_REL);

    if !src.exists() {
        return Err(format!("companion source not found: {}", src.display()));
    }

    for &(major, alias) in MATRIX {
        let committed = beams_dir.join(format!("rizer_companion_otp{major}.beam"));

        if !committed.exists() {
            return Err(format!(
                "check-companion-beams: committed .beam missing for OTP {major}: {}",
                committed.display()
            ));
        }

        let tmpdir =
            tempfile::tempdir().map_err(|e| format!("OTP {major}: creating temp dir: {e}"))?;

        let status = Command::new("mise")
            .args([
                "x",
                alias,
                "--",
                "erlc",
                "-W",
                "+deterministic",
                "+debug_info",
                "-o",
                tmpdir.path().to_str().ok_or("non-UTF-8 tmpdir path")?,
                src.to_str().ok_or("non-UTF-8 source path")?,
            ])
            .status()
            .map_err(|e| format!("OTP {major}: failed to spawn mise: {e}"))?;

        if !status.success() {
            return Err(format!(
                "OTP {major}: erlc (alias {alias}) failed (exit {})",
                status.code().unwrap_or(-1)
            ));
        }

        let beam_tmp = tmpdir.path().join("rizer_companion.beam");
        if !beam_tmp.exists() {
            return Err(format!(
                "OTP {major}: erlc did not produce rizer_companion.beam in {}",
                tmpdir.path().display()
            ));
        }

        assert_vsn(&beam_tmp, major, alias)?;

        let fresh =
            fs::read(&beam_tmp).map_err(|e| format!("OTP {major}: reading fresh .beam: {e}"))?;
        let committed_bytes = fs::read(&committed)
            .map_err(|e| format!("OTP {major}: reading committed .beam: {e}"))?;

        if fresh != committed_bytes {
            return Err(format!(
                "check-companion-beams: OTP {major}: committed .beam differs from \
                 freshly compiled output -- run `cargo xtask gen-companion-beams` \
                 and commit the updated .beams"
            ));
        }

        eprintln!("check-companion-beams: OTP {major} ({alias}) ok");
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Shell out to `erl -noshell -eval` to read the `vsn` attribute from a
/// compiled `.beam` and assert it equals 1 (the current COMPANION_PROTOCOL_VSN).
fn assert_vsn(beam_path: &std::path::Path, major: u32, alias: &str) -> Result<(), String> {
    let path_str = beam_path
        .to_str()
        .ok_or("non-UTF-8 beam path for vsn check")?;

    // Strip the .beam extension: beam_lib:chunks wants the module path without it.
    let module_path = path_str.strip_suffix(".beam").unwrap_or(path_str);

    // Build the Erlang eval expression. We use string concatenation rather than
    // format!() to avoid fighting Rust's brace-escaping rules for the Erlang
    // pattern-match syntax.
    let eval = String::new()
        + "{ok, {_, [{'attributes', Attrs}]}} = beam_lib:chunks(\""
        + module_path
        + "\", [attributes]), "
        + "Vsn = proplists:get_value(vsn, Attrs), "
        + "io:format(\"~p~n\", [Vsn]), "
        + "halt(0).";

    let out = Command::new("mise")
        .args(["x", alias, "--", "erl", "-noshell", "-eval", &eval])
        .output()
        .map_err(|e| format!("OTP {major}: failed to spawn erl for vsn check: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("OTP {major}: vsn check erl eval failed: {stderr}"));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let trimmed = stdout.trim();
    let expected = format!("[{EXPECTED_VSN}]");

    if trimmed != expected {
        return Err(format!(
            "OTP {major}: expected vsn={expected} in {}, got {trimmed:?}; \
             protocol version mismatch -- update EXPECTED_VSN, \
             rizer_companion_beams::COMPANION_PROTOCOL_VSN, \
             and the .erl source together",
            beam_path.display()
        ));
    }

    Ok(())
}

/// Resolve the path to the companion `beams/` output directory (used by
/// tests that want to inspect committed blobs without going through
/// `all()`).
#[allow(dead_code)]
pub(crate) fn beams_dir() -> PathBuf {
    xtask_dir().join(BEAMS_DIR_REL)
}
