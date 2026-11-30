//! Companion-beams matrix builder.
//!
//! Compiles `crates/erly-beam/companion/erly_companion.erl`
//! against each supported peer-OTP major via the mise-registered `erlc`,
//! writing per-major `.beam` blobs to
//! `crates/erly-beam/beams/erly_companion_otp<N>.beam`.
//!
//! `gen` is the rebuild; `check` re-runs `gen` into a temp dir and
//! asserts byte-equality against the committed blobs (drift gate).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use md5::{Digest, Md5};

use crate::otp_matrix::{ErlangRow, OtpMatrix};
use crate::workspace::workspace_root;

fn xtask_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn load_matrix() -> Result<OtpMatrix, String> {
    load_roster(&workspace_root()?)
}

/// Generation and verification both iterate the `[[erlang]]` rows, so an empty
/// roster would let each "succeed" without compiling or comparing one artifact.
fn load_roster(root: &Path) -> Result<OtpMatrix, String> {
    let matrix = OtpMatrix::load(root)?;
    if matrix.erlang_rows.is_empty() {
        return Err(format!(
            "{} has no [[erlang]] rows; the companion fixtures need at least one",
            crate::otp_matrix::manifest_path(root).display()
        ));
    }
    Ok(matrix)
}

const COMPANION_SRC_REL: &str = "../erly-beam/companion/erly_companion.erl";
const BEAMS_DIR_REL: &str = "../erly-beam/beams";
const OTP_MATRIX_REL: &str = "../../otp-matrix.toml";
const MISE_TOML_REL: &str = "../../mise.toml";

fn cache_file_path() -> Result<PathBuf, String> {
    let root = workspace_root()?;
    Ok(crate::target_dir(&root).join("xtask-cache/check-companion-beams.digest"))
}

/// Expected wire-protocol version of the companion. Must equal
/// `erly_companion_beams::COMPANION_PROTOCOL_VSN` and the
/// `-vsn(N)` attribute inside `erly_companion.erl`. Bumping any of
/// the three is a coordinated change.
const EXPECTED_VSN: u32 = 6;

/// Compile `erly_companion.erl` against every OTP major in the matrix
/// and write the resulting `.beam` files to the committed `beams/`
/// directory.  Idempotent on a clean tree.
pub fn gen_companion_beams() -> Result<(), String> {
    let dir = xtask_dir();
    let matrix = load_matrix()?;
    let src = dir.join(COMPANION_SRC_REL);
    let beams_dir = dir.join(BEAMS_DIR_REL);

    if !src.exists() {
        return Err(format!("companion source not found: {}", src.display()));
    }

    fs::create_dir_all(&beams_dir)
        .map_err(|e| format!("creating beams dir {}: {e}", beams_dir.display()))?;

    for row in &matrix.erlang_rows {
        let outfile = beams_dir.join(format!("erly_companion_otp{}.beam", row.major));

        let tmpdir = tempfile::tempdir()
            .map_err(|e| format!("OTP {}: creating temp dir: {e}", row.major))?;

        compile_companion(&src, tmpdir.path(), row)?;

        let beam_tmp = tmpdir.path().join("erly_companion.beam");
        if !beam_tmp.exists() {
            return Err(format!(
                "OTP {}: erlc did not produce erly_companion.beam in {}",
                row.major,
                tmpdir.path().display()
            ));
        }

        // Assert the vsn attribute in the compiled .beam matches the expected
        // protocol version (EXPECTED_VSN).
        assert_vsn(&beam_tmp, row)?;

        fs::copy(&beam_tmp, &outfile).map_err(|e| {
            format!(
                "OTP {}: copying {} -> {}: {e}",
                row.major,
                beam_tmp.display(),
                outfile.display()
            )
        })?;

        eprintln!(
            "gen-companion-beams: OTP {} ({}) -> {}",
            row.major,
            row.tool(),
            outfile.display()
        );
    }

    Ok(())
}

/// Re-compile every matrix row into a temp dir and byte-compare against
/// the committed `.beam` files.  Fails if any differ.  Also re-asserts the
/// vsn attribute on each generated blob.
///
/// Cached on the digest of (`.erl` source, every committed `.beam`,
/// `otp-matrix.toml`, `mise.toml`). When the digest matches the previous successful run
/// stored under `target/xtask-cache/`, the per-OTP `erlc` invocations
/// are skipped -- nothing depends on a fresh compile when none of the
/// inputs changed. The cache is invalidated automatically when any
/// input or any matrix row changes; deleting the cache file forces a
/// rerun.
pub fn check_companion_beams() -> Result<(), String> {
    let dir = xtask_dir();
    let matrix = load_matrix()?;
    let src = dir.join(COMPANION_SRC_REL);
    let beams_dir = dir.join(BEAMS_DIR_REL);

    if !src.exists() {
        return Err(format!("companion source not found: {}", src.display()));
    }

    let cache_path = cache_file_path()?;
    let current_digest = compute_inputs_digest(&dir, &src, &beams_dir)?;
    if let Some(cached) = read_cached_digest(&cache_path)
        && cached == current_digest
    {
        for row in &matrix.erlang_rows {
            eprintln!(
                "check-companion-beams: OTP {} ({}) ok (cached)",
                row.major,
                row.tool()
            );
        }
        return Ok(());
    }

    for row in &matrix.erlang_rows {
        let committed = beams_dir.join(format!("erly_companion_otp{}.beam", row.major));

        if !committed.exists() {
            return Err(format!(
                "check-companion-beams: committed .beam missing for OTP {}: {}",
                row.major,
                committed.display()
            ));
        }

        let tmpdir = tempfile::tempdir()
            .map_err(|e| format!("OTP {}: creating temp dir: {e}", row.major))?;

        compile_companion(&src, tmpdir.path(), row)?;

        let beam_tmp = tmpdir.path().join("erly_companion.beam");
        if !beam_tmp.exists() {
            return Err(format!(
                "OTP {}: erlc did not produce erly_companion.beam in {}",
                row.major,
                tmpdir.path().display()
            ));
        }

        assert_vsn(&beam_tmp, row)?;

        let fresh = fs::read(&beam_tmp)
            .map_err(|e| format!("OTP {}: reading fresh .beam: {e}", row.major))?;
        let committed_bytes = fs::read(&committed)
            .map_err(|e| format!("OTP {}: reading committed .beam: {e}", row.major))?;

        if fresh != committed_bytes {
            return Err(format!(
                "check-companion-beams: OTP {}: committed .beam differs from \
                 freshly compiled output -- run `cargo xtask gen-companion-beams` \
                 and commit the updated .beams",
                row.major
            ));
        }

        eprintln!(
            "check-companion-beams: OTP {} ({}) ok",
            row.major,
            row.tool()
        );
    }

    write_cached_digest(&cache_path, &current_digest)?;
    Ok(())
}

/// Hash every input that the `check-companion-beams` result depends on:
/// the `.erl` source, every committed `.beam` blob in the matrix, and
/// `otp-matrix.toml`, and the workspace `mise.toml`.
fn compute_inputs_digest(xtask_dir: &Path, src: &Path, beams_dir: &Path) -> Result<String, String> {
    let mut hasher = Md5::new();
    let matrix = load_matrix()?;

    let src_bytes =
        fs::read(src).map_err(|e| format!("hashing companion source {}: {e}", src.display()))?;
    hasher.update(b"src:");
    hasher.update(&src_bytes);

    for row in &matrix.erlang_rows {
        let beam_path = beams_dir.join(format!("erly_companion_otp{}.beam", row.major));
        let bytes = fs::read(&beam_path)
            .map_err(|e| format!("hashing committed .beam {}: {e}", beam_path.display()))?;
        hasher.update(format!("beam{}:", row.major).as_bytes());
        hasher.update(&bytes);
    }

    let matrix_path = xtask_dir.join(OTP_MATRIX_REL);
    let matrix_bytes = fs::read(&matrix_path)
        .map_err(|e| format!("hashing otp-matrix.toml {}: {e}", matrix_path.display()))?;
    hasher.update(b"otp-matrix:");
    hasher.update(&matrix_bytes);

    let mise_path = xtask_dir.join(MISE_TOML_REL);
    let mise_bytes = fs::read(&mise_path)
        .map_err(|e| format!("hashing mise.toml {}: {e}", mise_path.display()))?;
    hasher.update(b"mise:");
    hasher.update(&mise_bytes);

    let digest = hasher.finalize();
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

fn read_cached_digest(cache_path: &Path) -> Option<String> {
    fs::read_to_string(cache_path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn write_cached_digest(cache_path: &Path, digest: &str) -> Result<(), String> {
    if let Some(parent) = cache_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("creating cache dir {}: {e}", parent.display()))?;
    }
    fs::write(cache_path, digest)
        .map_err(|e| format!("writing cache file {}: {e}", cache_path.display()))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn compile_companion(src: &Path, out_dir: &Path, row: &ErlangRow) -> Result<(), String> {
    let tool = row.tool();
    let status = Command::new("mise")
        .args([
            "exec",
            &tool,
            "--",
            "erlc",
            "-W",
            "+deterministic",
            "+debug_info",
            "-o",
            out_dir.to_str().ok_or("non-UTF-8 output dir path")?,
            src.to_str().ok_or("non-UTF-8 source path")?,
        ])
        .status()
        .map_err(|e| format!("OTP {}: failed to spawn mise: {e}", row.major))?;

    if !status.success() {
        return Err(format!(
            "OTP {}: erlc ({tool}) failed (exit {})",
            row.major,
            status.code().unwrap_or(-1)
        ));
    }

    Ok(())
}

/// Shell out to `erl -noshell -eval` to read the `vsn` attribute from a
/// compiled `.beam` and assert it equals `EXPECTED_VSN` (the current
/// COMPANION_PROTOCOL_VSN, declared as a const above).
fn assert_vsn(beam_path: &std::path::Path, row: &ErlangRow) -> Result<(), String> {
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

    let tool = row.tool();
    let out = Command::new("mise")
        .args(["exec", &tool, "--", "erl", "-noshell", "-eval", &eval])
        .output()
        .map_err(|e| format!("OTP {}: failed to spawn erl for vsn check: {e}", row.major))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "OTP {}: vsn check erl eval failed: {stderr}",
            row.major
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let trimmed = stdout.trim();
    let expected = format!("[{EXPECTED_VSN}]");

    if trimmed != expected {
        return Err(format!(
            "OTP {}: expected vsn={expected} in {}, got {trimmed:?}; \
             protocol version mismatch -- update EXPECTED_VSN, \
             erly_companion_beams::COMPANION_PROTOCOL_VSN, \
             and the .erl source together",
            row.major,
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

const COMPANION_TEST_DIR_REL: &str = "../erly-beam/companion/test";

/// Compile the companion source AND the EUnit test source against the
/// pinned test OTP major and run `eunit:test/2` over the test module.
///
/// Race-coverage tests live here -- the `{nodedown, _}` arm's drain of
/// an already-queued `{dismiss, _}` / `{cleanup, _}`, and the
/// `monitor_node/2` notalive guard -- because they exercise
/// message-ordering shapes that the Rust-side unit tests cannot reach.
/// The EUnit runner is the smallest infrastructure that makes such
/// tests possible.
pub fn test_companion_beams() -> Result<(), String> {
    let dir = xtask_dir();
    let matrix = load_matrix()?;
    let test_row = matrix
        .erlang_rows
        .last()
        .ok_or("otp-matrix.toml has no [[erlang]] rows")?;
    let test_tool = test_row.tool();
    let src = dir.join(COMPANION_SRC_REL);
    let test_dir = dir.join(COMPANION_TEST_DIR_REL);

    if !src.exists() {
        return Err(format!("companion source not found: {}", src.display()));
    }
    if !test_dir.exists() {
        return Err(format!(
            "companion test directory not found: {}",
            test_dir.display()
        ));
    }

    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir for EUnit: {e}"))?;
    let tmp = tmpdir.path();

    // Compile companion source first.
    let status = Command::new("mise")
        .args([
            "exec",
            &test_tool,
            "--",
            "erlc",
            "-W",
            "+debug_info",
            "-o",
            tmp.to_str().ok_or("non-UTF-8 tmpdir path")?,
            src.to_str().ok_or("non-UTF-8 source path")?,
        ])
        .status()
        .map_err(|e| format!("spawning mise for erlc (companion): {e}"))?;
    if !status.success() {
        return Err(format!(
            "erlc on erly_companion.erl ({test_tool}) failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }

    // Compile every test source.
    let test_srcs: Vec<PathBuf> = fs::read_dir(&test_dir)
        .map_err(|e| format!("listing test dir {}: {e}", test_dir.display()))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("erl"))
        .collect();

    if test_srcs.is_empty() {
        return Err(format!(
            "no .erl test sources found in {}",
            test_dir.display()
        ));
    }

    let mut compile_args: Vec<&str> = vec![
        "exec",
        &test_tool,
        "--",
        "erlc",
        "-W",
        "+debug_info",
        "-pa",
        tmp.to_str().ok_or("non-UTF-8 tmpdir path")?,
        "-o",
        tmp.to_str().ok_or("non-UTF-8 tmpdir path")?,
    ];
    let test_srcs_str: Vec<&str> = test_srcs
        .iter()
        .map(|p| p.to_str().ok_or("non-UTF-8 test src path"))
        .collect::<Result<Vec<_>, _>>()?;
    compile_args.extend_from_slice(&test_srcs_str);
    let status = Command::new("mise")
        .args(&compile_args)
        .status()
        .map_err(|e| format!("spawning mise for erlc (tests): {e}"))?;
    if !status.success() {
        return Err(format!(
            "erlc on test sources ({test_tool}) failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }

    // Build the eunit:test/2 call for every test module discovered.
    let test_modules: Vec<String> = test_srcs
        .iter()
        .filter_map(|p| {
            p.file_stem()
                .and_then(|s| s.to_str())
                .map(|s| s.to_string())
        })
        .collect();
    if test_modules.is_empty() {
        return Err("no test modules resolved from test sources".to_string());
    }
    // Run as `eunit:test([module1, module2, ...], [verbose])` and assert ok.
    // The trailing `halt(case Result of ok -> 0; _ -> 1 end)` propagates a
    // non-zero exit on EUnit failure so the xtask surfaces a clean error.
    let module_list = test_modules.join(",");
    // Tests need to register themselves as the local node (the race tests
    // call `node()` and inject `{nodedown, node()}`). Pass `-sname erly_eunit`
    // so net_kernel starts; the node name itself is irrelevant.
    let eval = format!(
        "Result = eunit:test([{module_list}], [verbose]), \
         erlang:halt(case Result of ok -> 0; _ -> 1 end)."
    );
    let status = Command::new("mise")
        .args([
            "exec",
            &test_tool,
            "--",
            "erl",
            "-noshell",
            "-sname",
            "erly_eunit",
            "-pa",
            tmp.to_str().ok_or("non-UTF-8 tmpdir path")?,
            "-eval",
            &eval,
        ])
        .status()
        .map_err(|e| format!("spawning mise for erl: {e}"))?;
    if !status.success() {
        return Err(format!(
            "EUnit ({test_tool}) failed (exit {}); see verbose output above",
            status.code().unwrap_or(-1)
        ));
    }
    eprintln!(
        "test-companion-beams: ok ({} test module(s) on {test_tool})",
        test_modules.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_erlang_roster_is_refused_rather_than_trivially_satisfied() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            crate::otp_matrix::manifest_path(dir.path()),
            "erlang = []\n[canonical]\nerlang = \"29.1.2\"\nelixir = \"1.19.0-otp-29\"\ngleam = \"1.0.0\"\n",
        )
        .expect("write");
        let err = load_roster(dir.path()).expect_err("empty roster");
        assert!(err.contains("no [[erlang]] rows"), "{err}");
    }

    #[test]
    fn the_committed_roster_is_not_empty() {
        let root = workspace_root().expect("workspace root");
        assert!(!load_roster(&root).expect("loads").erlang_rows.is_empty());
    }
}
