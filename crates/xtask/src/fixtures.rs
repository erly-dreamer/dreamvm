//! `gen-fixtures` subcommand: recompile `.beam` fixtures from Erlang sources
//! under `crates/dreamvm-test-fixtures/sources/` via the mise-pinned OTP
//! toolchain and write provenance.
//!
//! ## Provenance format
//!
//! `fixtures/.provenance.toml` records:
//! - `otp_version`   -- the OTP version used to compile.
//! - `generated_at`  -- ISO-8601 UTC timestamp of last regeneration.
//! - `git_commit`    -- HEAD SHA at generation time.
//! - `[sources]`     -- per-file table: `stem.sha256` = hex SHA-256 of the
//!   `.erl` source bytes. This lets the freshness check detect when a
//!   source has been edited without re-running gen-fixtures.
//!
//! ## Idempotency (post-mortem #16)
//!
//! The `generated_at`, `git_commit`, and all `[sources]` entries are only
//! written when at least one source sha256 has changed relative to the
//! last-written provenance. Running `gen-fixtures` twice on an unchanged
//! tree produces identical `.provenance.toml` bytes -- the second run
//! detects no hash changes and leaves the file untouched.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use digest::Digest;
use sha2::Sha256;

use crate::oracle::{mise_available, read_pinned_otp_version, workspace_root};

/// A pair of (sources, outputs) directories the `gen-fixtures` and
/// `verify-fixtures` passes operate on.
///
/// `dreamvm-test-fixtures` holds the bulk of the `.erl` fixtures used by tests
/// (the historical home); `dreamvm-sched` holds production fixtures embedded
/// into the runtime (`dreamvm_app_master.beam` + `dreamvm_boot_driver.beam`
/// -- DREAM-shipped boot-protocol modules, used by `Scheduler::new` to
/// pre-register the start_application redirect target and boot executor).
/// ADR 0012: these fixtures moved from `dreamvm-application` to `dreamvm-sched`.
/// Each location has its own `.provenance.toml` so source-hash churn in one
/// does not invalidate the other.
struct FixtureLocation {
    /// Display label for diagnostic output.
    label: &'static str,
    /// Directory holding `.erl` (or future `.ex`/`.gleam`) source files.
    sources_dir: PathBuf,
    /// Directory `.beam` artefacts are written to. Also holds
    /// `.provenance.toml`.
    fixtures_dir: PathBuf,
}

/// All `gen-fixtures` / `verify-fixtures` source <-> artefact locations.
fn fixture_locations(workspace_root: &Path) -> Vec<FixtureLocation> {
    vec![
        FixtureLocation {
            label: "dreamvm-test-fixtures",
            sources_dir: workspace_root
                .join("crates")
                .join("dreamvm-test-fixtures")
                .join("sources"),
            fixtures_dir: workspace_root
                .join("crates")
                .join("dreamvm-test-fixtures")
                .join("fixtures"),
        },
        // ADR 0012: dreamvm-application removed from main; its production
        // fixtures (dreamvm_app_master + dreamvm_boot_driver) moved to
        // dreamvm-sched. The .erl sources are now in dreamvm-sched/sources/
        // (copied from the rust-ac branch); the .beam artefacts are generated
        // by `cargo xtask gen-fixtures` into dreamvm-sched/fixtures/.
        FixtureLocation {
            label: "dreamvm-sched",
            sources_dir: workspace_root
                .join("crates")
                .join("dreamvm-sched")
                .join("sources"),
            fixtures_dir: workspace_root
                .join("crates")
                .join("dreamvm-sched")
                .join("fixtures"),
        },
        FixtureLocation {
            label: "dreamvm-logging",
            sources_dir: workspace_root
                .join("crates")
                .join("dreamvm-logging")
                .join("sources"),
            fixtures_dir: workspace_root
                .join("crates")
                .join("dreamvm-logging")
                .join("fixtures"),
        },
    ]
}

pub fn cmd_gen_fixtures() -> Result<(), String> {
    let start = Instant::now();

    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    let mut compiled_total = 0usize;
    for loc in fixture_locations(&workspace_root) {
        compiled_total += gen_one_location(&loc, &workspace_root, &otp_version)?;
    }

    let elapsed = start.elapsed().as_secs_f32();
    eprintln!(
        "gen-fixtures: {compiled_total} fixture(s) regenerated against OTP {otp_version} in {elapsed:.1}s"
    );
    Ok(())
}

fn gen_one_location(
    loc: &FixtureLocation,
    workspace_root: &Path,
    otp_version: &str,
) -> Result<usize, String> {
    std::fs::create_dir_all(&loc.fixtures_dir)
        .map_err(|e| format!("creating fixtures dir {}: {e}", loc.fixtures_dir.display()))?;

    // Walk sources/ and classify by extension.
    let entries = std::fs::read_dir(&loc.sources_dir)
        .map_err(|e| format!("reading sources dir {}: {e}", loc.sources_dir.display()))?;

    let mut erl_sources: Vec<PathBuf> = Vec::new();

    for entry in entries {
        let entry = entry.map_err(|e| format!("reading sources entry: {e}"))?;
        let path = entry.path();
        match path.extension().and_then(|e| e.to_str()) {
            Some("erl") => erl_sources.push(path),
            Some("ex") => {
                // v0.2+: Elixir sources are reserved; skip at v0.1.
                eprintln!(
                    "gen-fixtures [{label}]: skipping {} (Elixir support is v0.2+)",
                    path.display(),
                    label = loc.label
                );
            }
            Some("gleam") => {
                // v0.3+: Gleam sources are reserved; skip at v0.1.
                eprintln!(
                    "gen-fixtures [{label}]: skipping {} (Gleam support is v0.3+)",
                    path.display(),
                    label = loc.label
                );
            }
            _ => {} // ignore other files (e.g. .gitkeep)
        }
    }

    erl_sources.sort();

    if erl_sources.is_empty() {
        return Err(format!(
            "gen-fixtures [{}]: no .erl sources found in {}",
            loc.label,
            loc.sources_dir.display()
        ));
    }

    // Compute sha256 for each source file BEFORE compiling. Used in provenance;
    // also enables idempotency checks (post-mortem #T + #16).
    let mut source_hashes: Vec<(String, String)> = Vec::new();
    for source in &erl_sources {
        let stem = source
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("?")
            .to_string();
        let sha256_hex = sha256_of_file(source)?;
        source_hashes.push((stem, sha256_hex));
    }

    let provenance_path = loc.fixtures_dir.join(".provenance.toml");
    let existing_hashes = read_existing_source_hashes(&provenance_path);

    let hashes_changed = source_hashes
        .iter()
        .any(|(stem, hash)| existing_hashes.get(stem.as_str()).map(String::as_str) != Some(hash))
        || existing_hashes.len() != source_hashes.len();

    let mut compiled = 0usize;
    for source in &erl_sources {
        let stem = source.file_stem().and_then(|s| s.to_str()).unwrap_or("?");
        eprintln!(
            "gen-fixtures [{label}]: compiling {stem}.erl ...",
            label = loc.label
        );
        compile_erl(source, &loc.sources_dir, &loc.fixtures_dir)?;
        compiled += 1;
    }

    if hashes_changed {
        let git_commit = current_git_commit(workspace_root)?;
        let generated_at = chrono_free_timestamp();

        let mut sources_section = String::new();
        for (stem, hash) in &source_hashes {
            sources_section.push_str(&format!("{stem} = \"{hash}\"\n"));
        }

        let provenance = format!(
            "# Generated by: cargo xtask gen-fixtures\n\
             # Do not hand-edit. Regenerate via the same command.\n\
             # [sources] records the SHA-256 of each .erl source file so that\n\
             # stale .beam files can be detected without re-running the OTP compiler.\n\
             # Post-mortem items #T + #16.\n\
             \n\
             otp_version  = \"{otp_version}\"\n\
             generated_at = \"{generated_at}\"\n\
             git_commit   = \"{git_commit}\"\n\
             \n\
             [sources]\n\
             {sources_section}"
        );
        std::fs::write(&provenance_path, &provenance)
            .map_err(|e| format!("writing {}: {e}", provenance_path.display()))?;
        eprintln!(
            "gen-fixtures [{label}]: provenance updated (source hashes changed)",
            label = loc.label
        );
    } else {
        eprintln!(
            "gen-fixtures [{label}]: provenance unchanged (all source hashes match)",
            label = loc.label
        );
    }

    Ok(compiled)
}

/// Compute the SHA-256 of a file's bytes and return it as a lowercase hex string.
///
/// OTP source hashes are used in `.provenance.toml` to detect stale `.beam`
/// files without re-running the OTP compiler. Uses `sha2::Sha256` from the
/// RustCrypto project (same dep as `dreamvm-bif-crypto`).
///
/// Post-mortem #T: "add sha256 of every .erl next to its .beam".
pub fn sha256_of_file(path: &Path) -> Result<String, String> {
    let bytes =
        std::fs::read(path).map_err(|e| format!("reading {} for sha256: {e}", path.display()))?;
    let hash = Sha256::digest(&bytes);
    Ok(format!("{hash:x}"))
}

/// Compute the SHA-256 of in-memory bytes and return it as a lowercase hex string.
///
/// Exposed for testing (known-content sha256 verification).
#[cfg_attr(not(test), allow(dead_code))]
pub fn sha256_of_bytes(bytes: &[u8]) -> String {
    let hash = Sha256::digest(bytes);
    format!("{hash:x}")
}

/// Read the `[sources]` table from an existing `.provenance.toml` file.
///
/// Returns a map of `stem -> sha256_hex`. If the file does not exist or
/// cannot be parsed, returns an empty map so the caller falls back to a
/// full rewrite.
///
/// This is intentionally a best-effort read: we would rather rewrite
/// provenance than skip a required update due to a parse glitch.
pub fn read_existing_source_hashes(provenance_path: &Path) -> HashMap<String, String> {
    let text = match std::fs::read_to_string(provenance_path) {
        Ok(t) => t,
        Err(_) => return HashMap::new(),
    };
    let table: toml::Value = match toml::from_str(&text) {
        Ok(v) => v,
        Err(_) => return HashMap::new(),
    };
    let sources = match table.get("sources").and_then(|v| v.as_table()) {
        Some(t) => t,
        None => return HashMap::new(),
    };
    sources
        .iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
        .collect()
}

/// Verify that each `.erl` source in `sources/` has a sha256 that matches the
/// corresponding entry in `.provenance.toml`, without recompiling anything.
///
/// ## Purpose
///
/// Guards against a class of inconsistency where someone edits a `.erl` source
/// file but forgets to re-run `cargo xtask gen-fixtures`. The committed `.beam`
/// would then disagree with the committed `.erl`. This command makes that
/// detectable in CI without requiring the OTP toolchain to be present.
///
/// ## What it checks
///
/// For each entry in `.provenance.toml [sources]`:
/// 1. Locate the corresponding `.erl` file in `sources/`.
/// 2. Recompute its sha256.
/// 3. Compare against the recorded hash.
///
/// Mismatches are reported as errors. Missing source files (e.g. a provenance
/// entry for a fixture whose `.erl` was deleted) are also flagged.
///
/// ## What it does NOT do
///
/// Does not recompile, does not regenerate `.beam` files, does not modify
/// `.provenance.toml`. Read-only by design so it is safe to run in CI.
pub fn cmd_verify_fixtures() -> Result<(), String> {
    let workspace_root = workspace_root()?;

    let mut mismatches: Vec<String> = Vec::new();
    let mut ok_count = 0usize;

    for loc in fixture_locations(&workspace_root) {
        let provenance_path = loc.fixtures_dir.join(".provenance.toml");
        let recorded = read_existing_source_hashes(&provenance_path);
        if recorded.is_empty() {
            return Err(format!(
                "verify-fixtures [{}]: {} is missing or has no [sources] table; \
                 run `cargo xtask gen-fixtures` first",
                loc.label,
                provenance_path.display()
            ));
        }

        let mut stems: Vec<&str> = recorded.keys().map(String::as_str).collect();
        stems.sort();

        for stem in &stems {
            let erl_path = loc.sources_dir.join(format!("{stem}.erl"));
            if !erl_path.exists() {
                mismatches.push(format!(
                    "MISSING source [{}]: {stem}.erl (recorded in provenance but not found in {})",
                    loc.label,
                    loc.sources_dir.display()
                ));
                continue;
            }
            let actual = sha256_of_file(&erl_path)?;
            let expected = &recorded[*stem];
            if &actual == expected {
                eprintln!("verify-fixtures [{}]: ok  {stem}.erl", loc.label);
                ok_count += 1;
            } else {
                mismatches.push(format!(
                    "HASH MISMATCH [{}]: {stem}.erl\n  provenance: {expected}\n  actual:     {actual}\n  \
                     (source was edited without running `cargo xtask gen-fixtures`)",
                    loc.label
                ));
            }
        }
    }

    if mismatches.is_empty() {
        eprintln!("verify-fixtures: all {ok_count} fixture(s) match provenance -- ok");
        Ok(())
    } else {
        for m in &mismatches {
            eprintln!("{m}");
        }
        Err(format!(
            "verify-fixtures: {} mismatch(es) detected (see above)",
            mismatches.len()
        ))
    }
}

/// Verify each committed `fixtures/otp/<mod>.beam` against the byte-for-byte
/// copy in the `mise.toml`-pinned OTP installation.
///
/// ## Purpose
///
/// The OTP behaviour modules (gen_server, supervisor, lists, ...) are copied
/// verbatim from the pinned OTP install. Unlike the user-written `.erl`
/// fixtures, there is no source in `sources/` to hash, so `verify-fixtures`
/// cannot detect drift in them. If `mise.toml` is bumped to a new OTP version
/// without re-copying these `.beam` files, DREAM would be testing against the
/// wrong reference -- a silent OTP-version drift, exactly what
/// ecosystem-citizenship.md forbids.
///
/// ## What it checks
///
/// For each `otp/<mod>` fixture: resolve the pinned OTP's copy via
/// `mise exec -- erl -noshell -eval "io:put_chars(code:which(<mod>))"`, read
/// both files, and compare bytes. Any mismatch (or a module the pinned OTP
/// cannot locate) is an error.
///
/// Requires the pinned OTP toolchain (mise); errors with a clear message if
/// mise is unavailable.
pub fn cmd_verify_otp_fixtures() -> Result<(), String> {
    if !mise_available() {
        return Err(
            "mise not found on PATH; verify-otp-fixtures needs the pinned \
             OTP toolchain to locate the reference .beam files. Install via \
             https://mise.jdx.dev/ then run `mise install`."
                .to_string(),
        );
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;
    let otp_dir = workspace_root
        .join("crates")
        .join("dreamvm-test-fixtures")
        .join("fixtures")
        .join("otp");

    if !otp_dir.is_dir() {
        return Err(format!(
            "otp fixtures directory not found at {}",
            otp_dir.display()
        ));
    }

    // Enumerate the committed otp/<mod>.beam files.
    let mut modules: Vec<String> = Vec::new();
    for entry in std::fs::read_dir(&otp_dir)
        .map_err(|e| format!("reading otp fixtures dir {}: {e}", otp_dir.display()))?
    {
        let entry = entry.map_err(|e| format!("reading otp dir entry: {e}"))?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("beam")
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            modules.push(stem.to_string());
        }
    }
    modules.sort();

    if modules.is_empty() {
        return Err(format!("no .beam files found in {}", otp_dir.display()));
    }

    let mut mismatches: Vec<String> = Vec::new();
    let mut ok_count = 0usize;

    for module in &modules {
        let committed_path = otp_dir.join(format!("{module}.beam"));

        // Resolve the pinned OTP's copy via code:which/1.
        let eval = format!("io:put_chars(code:which({module})), halt().");
        let out = Command::new("mise")
            .args(["exec", "--", "erl", "-noshell", "-eval", &eval])
            .current_dir(&workspace_root)
            .output()
            .map_err(|e| format!("spawning erl for code:which({module}): {e}"))?;

        if !out.status.success() {
            mismatches.push(format!(
                "{module}: erl code:which/1 exited {}: {}",
                out.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
            continue;
        }

        let which = String::from_utf8_lossy(&out.stdout);
        let which = which.trim();
        // code:which returns the atom `non_existing` when the module is not on
        // the pinned OTP's path.
        if which.is_empty() || which == "non_existing" {
            mismatches.push(format!(
                "{module}: not found in pinned OTP {otp_version} (code:which returned {which:?})"
            ));
            continue;
        }

        let pinned_bytes = match std::fs::read(which) {
            Ok(b) => b,
            Err(e) => {
                mismatches.push(format!("{module}: reading pinned {which}: {e}"));
                continue;
            }
        };
        let committed_bytes = std::fs::read(&committed_path)
            .map_err(|e| format!("reading committed {}: {e}", committed_path.display()))?;

        if pinned_bytes == committed_bytes {
            eprintln!("verify-otp-fixtures: ok  otp/{module}.beam");
            ok_count += 1;
        } else {
            mismatches.push(format!(
                "DRIFT: otp/{module}.beam differs from pinned OTP {otp_version}\n  \
                 pinned:    {which} ({} bytes)\n  committed: {} ({} bytes)\n  \
                 (re-copy the .beam from the pinned install, or the OTP pin was bumped \
                 without regenerating fixtures)",
                pinned_bytes.len(),
                committed_path.display(),
                committed_bytes.len(),
            ));
        }
    }

    if mismatches.is_empty() {
        eprintln!(
            "verify-otp-fixtures: all {ok_count} OTP fixture(s) match pinned OTP {otp_version} -- ok"
        );
        Ok(())
    } else {
        for m in &mismatches {
            eprintln!("{m}");
        }
        Err(format!(
            "verify-otp-fixtures: {} mismatch(es) detected (see above)",
            mismatches.len()
        ))
    }
}

/// Compile a single `.erl` file into `out_dir` via `mise exec -- erlc`.
///
/// The compilation is run with `sources_dir` as the working directory so
/// that the source path passed to erlc is a simple filename, which keeps
/// error messages clean.
///
/// Determinism is enforced via two mechanisms:
///
/// - The `+deterministic` flag tells erlc to zero out cwd, source path,
///   and compile-options in the `CInf` chunk so identical sources +
///   identical OTP produce identical bytes regardless of where they were
///   compiled.
/// - `ERL_AFLAGS`, `ERL_FLAGS`, and `ERLC_EMULATOR` are scrubbed from
///   the subprocess environment. Those variables are honoured by `erlc`
///   and would silently perturb output across machines if set.
fn compile_erl(source_path: &Path, sources_dir: &Path, out_dir: &Path) -> Result<(), String> {
    let file_name = source_path
        .file_name()
        .ok_or_else(|| format!("source has no filename: {}", source_path.display()))?;

    let out = Command::new("mise")
        .args(["exec", "--", "erlc", "+deterministic", "-o"])
        .arg(out_dir)
        .arg(file_name)
        .current_dir(sources_dir)
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_FLAGS")
        .env_remove("ERLC_EMULATOR")
        .output()
        .map_err(|e| format!("spawning erlc for {}: {e}", source_path.display()))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "erlc failed for {}:\n{}",
            source_path.display(),
            stderr.trim()
        ));
    }
    Ok(())
}

/// Return the current HEAD commit hash via `git rev-parse HEAD`.
fn current_git_commit(workspace_root: &Path) -> Result<String, String> {
    let out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(workspace_root)
        .output()
        .map_err(|e| format!("spawning git rev-parse: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git rev-parse HEAD failed: {}", stderr.trim()));
    }
    String::from_utf8(out.stdout)
        .map(|s| s.trim().to_string())
        .map_err(|e| format!("git rev-parse output not UTF-8: {e}"))
}

/// Return an ISO 8601 UTC timestamp using only std facilities.
///
/// Format: `YYYY-MM-DDTHH:MM:SSZ`. We derive the timestamp from
/// `SystemTime::now()` without pulling in a date/time crate.
fn chrono_free_timestamp() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};

    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    // Decompose Unix timestamp into calendar components (Gregorian calendar,
    // UTC). Algorithm: Euclidean decomposition -- no leap seconds.
    let s = secs % 60;
    let m = (secs / 60) % 60;
    let h = (secs / 3600) % 24;
    let days = secs / 86400; // days since 1970-01-01

    // Gregorian calendar from day count (algorithm by Howard Hinnant, public domain).
    let z = days as i64 + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };

    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Known-content sha256 test: empty bytes.
    ///
    /// `sha256("") = e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855`
    /// Verified against: `echo -n "" | sha256sum` and
    /// `crypto:hash(sha256, <<>>) = <<227,176,...>>` in OTP.
    #[test]
    fn sha256_of_empty_bytes_is_known_value() {
        let hash = sha256_of_bytes(b"");
        assert_eq!(
            hash, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            "SHA-256 of empty bytes must match the well-known constant"
        );
    }

    /// Known-content sha256 test: the ASCII string "hello".
    ///
    /// `sha256("hello") = 2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824`
    /// Verified against: `echo -n "hello" | sha256sum` and
    /// `crypto:hash(sha256, <<"hello">>) in OTP.
    #[test]
    fn sha256_of_hello_is_known_value() {
        let hash = sha256_of_bytes(b"hello");
        assert_eq!(
            hash, "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
            "SHA-256 of 'hello' must match the well-known constant"
        );
    }

    /// Two different inputs must produce different hashes.
    #[test]
    fn sha256_differs_for_different_inputs() {
        let h1 = sha256_of_bytes(b"abc");
        let h2 = sha256_of_bytes(b"def");
        assert_ne!(
            h1, h2,
            "different inputs must produce different sha256 hashes"
        );
    }

    /// Same input always produces the same hash (determinism).
    #[test]
    fn sha256_is_deterministic() {
        let h1 = sha256_of_bytes(b"dreamvm");
        let h2 = sha256_of_bytes(b"dreamvm");
        assert_eq!(
            h1, h2,
            "same input must always produce the same sha256 hash"
        );
    }

    /// The hash is a 64-character hex string (256 bits = 32 bytes = 64 hex chars).
    #[test]
    fn sha256_output_is_64_char_hex() {
        let hash = sha256_of_bytes(b"test");
        assert_eq!(hash.len(), 64, "sha256 hex output must be 64 characters");
        assert!(
            hash.chars().all(|c| c.is_ascii_hexdigit()),
            "sha256 hex output must contain only hex digits"
        );
    }

    /// `read_existing_source_hashes` returns an empty map when the file does
    /// not exist, so the first `gen-fixtures` run always writes provenance.
    #[test]
    fn read_existing_hashes_missing_file_returns_empty() {
        // Use a path that cannot exist (a directory that holds no such file).
        let path = std::path::Path::new("/tmp/dreamvm_test_no_such_provenance_xyzzy.toml");
        // Make sure it really doesn't exist (best-effort removal of any leftover).
        let _ = std::fs::remove_file(path);
        let hashes = read_existing_source_hashes(path);
        assert!(
            hashes.is_empty(),
            "missing provenance file must return empty hash map"
        );
    }

    /// `read_existing_source_hashes` correctly parses a well-formed provenance
    /// file and returns the `[sources]` entries.
    #[test]
    fn read_existing_hashes_parses_sources_table() {
        let path = std::path::Path::new("/tmp/dreamvm_test_provenance_parse.toml");

        let content = "\
otp_version  = \"28.3\"\n\
generated_at = \"2026-01-01T00:00:00Z\"\n\
git_commit   = \"abc123\"\n\
\n\
[sources]\n\
factorial = \"deadbeef\"\n\
arith     = \"cafebabe\"\n\
";
        std::fs::write(path, content).expect("write must succeed");

        let hashes = read_existing_source_hashes(path);
        let _ = std::fs::remove_file(path);

        assert_eq!(hashes.len(), 2, "must parse exactly 2 source entries");
        assert_eq!(
            hashes.get("factorial").map(String::as_str),
            Some("deadbeef"),
            "factorial hash must match"
        );
        assert_eq!(
            hashes.get("arith").map(String::as_str),
            Some("cafebabe"),
            "arith hash must match"
        );
    }

    /// `read_existing_source_hashes` returns an empty map for a corrupt file,
    /// so `gen-fixtures` falls back to a full rewrite rather than skipping.
    #[test]
    fn read_existing_hashes_corrupt_file_returns_empty() {
        let path = std::path::Path::new("/tmp/dreamvm_test_provenance_corrupt.toml");
        std::fs::write(path, "this is not valid TOML ][[[").expect("write must succeed");

        let hashes = read_existing_source_hashes(path);
        let _ = std::fs::remove_file(path);

        assert!(
            hashes.is_empty(),
            "corrupt provenance file must return empty hash map"
        );
    }
}
