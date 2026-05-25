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
use std::path::{Path, PathBuf};
use std::process::Command;

use md5::{Digest, Md5};

use super::shared::xtask_dir;

const COMPANION_SRC_REL: &str = "../rizer-companion-beams/companion/rizer_companion.erl";
const BEAMS_DIR_REL: &str = "../rizer-companion-beams/beams";
const MISE_TOML_REL: &str = "../../mise.toml";
const CACHE_FILE_REL: &str = "../../target/xtask-cache/check-companion-beams.digest";

/// Expected wire-protocol version of the companion. Must equal
/// `rizer_companion_beams::COMPANION_PROTOCOL_VSN` and the
/// `-vsn(N)` attribute inside `rizer_companion.erl`. Bumping any of
/// the three is a coordinated change.
const EXPECTED_VSN: u32 = 5;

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
        // protocol version (EXPECTED_VSN).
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
///
/// Cached on the digest of (`.erl` source, every committed `.beam`,
/// `mise.toml`). When the digest matches the previous successful run
/// stored under `target/xtask-cache/`, the per-OTP `erlc` invocations
/// are skipped -- nothing depends on a fresh compile when none of the
/// inputs changed. The cache is invalidated automatically when any
/// input or any matrix row changes; deleting the cache file forces a
/// rerun.
pub fn check_companion_beams() -> Result<(), String> {
    let dir = xtask_dir();
    let src = dir.join(COMPANION_SRC_REL);
    let beams_dir = dir.join(BEAMS_DIR_REL);

    if !src.exists() {
        return Err(format!("companion source not found: {}", src.display()));
    }

    let cache_path = dir.join(CACHE_FILE_REL);
    let current_digest = compute_inputs_digest(&dir, &src, &beams_dir)?;
    if let Some(cached) = read_cached_digest(&cache_path)
        && cached == current_digest
    {
        for &(major, alias) in MATRIX {
            eprintln!("check-companion-beams: OTP {major} ({alias}) ok (cached)");
        }
        return Ok(());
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

    write_cached_digest(&cache_path, &current_digest)?;
    Ok(())
}

/// Hash every input that the `check-companion-beams` result depends on:
/// the `.erl` source, every committed `.beam` blob in the matrix, and
/// the workspace `mise.toml` (pin changes invalidate the cache because
/// erlc output is OTP-major-specific).
fn compute_inputs_digest(xtask_dir: &Path, src: &Path, beams_dir: &Path) -> Result<String, String> {
    let mut hasher = Md5::new();

    let src_bytes =
        fs::read(src).map_err(|e| format!("hashing companion source {}: {e}", src.display()))?;
    hasher.update(b"src:");
    hasher.update(&src_bytes);

    for &(major, _alias) in MATRIX {
        let beam_path = beams_dir.join(format!("rizer_companion_otp{major}.beam"));
        let bytes = fs::read(&beam_path)
            .map_err(|e| format!("hashing committed .beam {}: {e}", beam_path.display()))?;
        hasher.update(format!("beam{major}:").as_bytes());
        hasher.update(&bytes);
    }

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

/// Shell out to `erl -noshell -eval` to read the `vsn` attribute from a
/// compiled `.beam` and assert it equals `EXPECTED_VSN` (the current
/// COMPANION_PROTOCOL_VSN, declared as a const above).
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

const COMPANION_TEST_DIR_REL: &str = "../rizer-companion-beams/companion/test";

/// Default OTP major to run the companion EUnit suite against. We pick
/// one (the newest in the matrix) for the EUnit lane rather than every
/// row; the receive-shape / module-API tests are not version-sensitive,
/// and running them once is enough to catch the regressions the suite
/// guards. The per-major `.beam` build is exercised separately by
/// `check-companion-beams`.
const TEST_OTP_ALIAS: &str = "erlang@28.3";

/// Compile the companion source AND the EUnit test source against the
/// pinned test OTP major and run `eunit:test/2` over the test module.
///
/// Race-coverage tests live here (the `{nodedown, _}` drain of
/// `{dismiss, _}` / `{cleanup, _}` from commit 847de884, and the
/// `monitor_node/2` notalive guard from the same commit) because they
/// exercise message-ordering shapes that the Rust-side unit tests
/// cannot reach. The EUnit runner is the smallest infrastructure that
/// makes such tests possible.
pub fn test_companion_beams() -> Result<(), String> {
    let dir = xtask_dir();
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
            "x",
            TEST_OTP_ALIAS,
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
            "erlc on rizer_companion.erl ({TEST_OTP_ALIAS}) failed (exit {})",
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
        "x",
        TEST_OTP_ALIAS,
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
            "erlc on test sources ({TEST_OTP_ALIAS}) failed (exit {})",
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
    // call `node()` and inject `{nodedown, node()}`). Pass `-sname rizer_eunit`
    // so net_kernel starts; the node name itself is irrelevant.
    let eval = format!(
        "Result = eunit:test([{module_list}], [verbose]), \
         erlang:halt(case Result of ok -> 0; _ -> 1 end)."
    );
    let status = Command::new("mise")
        .args([
            "x",
            TEST_OTP_ALIAS,
            "--",
            "erl",
            "-noshell",
            "-sname",
            "rizer_eunit",
            "-pa",
            tmp.to_str().ok_or("non-UTF-8 tmpdir path")?,
            "-eval",
            &eval,
        ])
        .status()
        .map_err(|e| format!("spawning mise for erl: {e}"))?;
    if !status.success() {
        return Err(format!(
            "EUnit ({TEST_OTP_ALIAS}) failed (exit {}); see verbose output above",
            status.code().unwrap_or(-1)
        ));
    }
    eprintln!(
        "test-companion-beams: ok ({} test module(s) on {TEST_OTP_ALIAS})",
        test_modules.len()
    );
    Ok(())
}
