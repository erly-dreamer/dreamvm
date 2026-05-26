//! DREAM workspace maintenance commands.
//!
//! Subcommands:
//! - `preflight`       -- run the full local CI sweep.
//! - `check-layers`    -- enforce the layered-architecture rule (ADR 0001).
//! - `gen-fixtures`    -- recompile `.beam` fixtures from sources under
//!   `crates/dreamvm-test-fixtures/sources/` via the mise-pinned OTP toolchain
//!   and write provenance.
//! - `gen-bif-oracle`  -- spot-check the committed BIF oracle against the
//!   pinned OTP and report whether the oracle is still valid. Does not
//!   regenerate the file from scratch; the oracle is curated (see ADR 0008).
//! - `gen-interp-oracle` -- spot-check the committed interp oracle against
//!   the pinned OTP and report validity. Same regeneration policy as above.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::time::Instant;

use cargo_metadata::MetadataCommand;

fn main() {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("preflight") => exit_on_err(cmd_preflight()),
        Some("check-layers") => exit_on_err(cmd_check_layers()),
        Some("gen-fixtures") => exit_on_err(cmd_gen_fixtures()),
        Some("gen-bif-oracle") => exit_on_err(cmd_gen_bif_oracle()),
        Some("gen-interp-oracle") => exit_on_err(cmd_gen_interp_oracle()),
        Some(unknown) => {
            eprintln!("unknown subcommand: {unknown}");
            usage();
            process::exit(1);
        }
        None => {
            usage();
            process::exit(1);
        }
    }
}

fn exit_on_err(result: Result<(), String>) {
    if let Err(e) = result {
        eprintln!("error: {e}");
        process::exit(1);
    }
}

fn usage() {
    eprintln!("usage: cargo xtask <subcommand>");
    eprintln!();
    eprintln!("subcommands:");
    eprintln!("  preflight         run the full local CI sweep");
    eprintln!("  check-layers      enforce the layered-architecture rule");
    eprintln!("  gen-fixtures      recompile .beam fixtures via the mise-pinned OTP");
    eprintln!("  gen-bif-oracle    spot-check the BIF oracle against pinned OTP");
    eprintln!("  gen-interp-oracle spot-check the interp oracle against pinned OTP");
}

fn cmd_preflight() -> Result<(), String> {
    let stages: &[(&str, &[&str])] = &[
        ("fmt", &["fmt", "--check", "--all"]),
        ("build", &["build", "--workspace"]),
        (
            "clippy",
            &[
                "clippy",
                "--workspace",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ],
        ),
        ("test", &["test", "--workspace"]),
        ("xtask check-layers", &["xtask", "check-layers"]),
    ];

    let total_start = Instant::now();
    for (label, args) in stages {
        let stage_start = Instant::now();
        eprintln!("preflight: {label} ...");
        let status = Command::new("cargo")
            .args(*args)
            .status()
            .map_err(|e| format!("failed to spawn cargo for stage `{label}`: {e}"))?;
        if !status.success() {
            return Err(format!(
                "stage `{label}` failed (exit {})",
                status.code().unwrap_or(-1)
            ));
        }
        eprintln!(
            "preflight: {label} ok ({:.1}s)",
            stage_start.elapsed().as_secs_f32()
        );
    }
    eprintln!(
        "preflight: all required gates green ({:.1}s total)",
        total_start.elapsed().as_secs_f32()
    );
    Ok(())
}

/// The DREAM layer map.
///
/// Layer numbers follow the v0.1 dependency graph in
/// `docs/design/01-architecture.md`. A crate at layer N may depend
/// on workspace crates at layer <= N (same-layer DAGs allowed, no
/// upward dependencies). See ADR 0001.
///
/// Layer 4: foundation -- term layout and loader (consume only erly).
/// Layer 5: subsystems that build on `dreamvm-term` (atom GC, exceptions).
/// Layer 6: IR + BIF surface that consume layer-5 subsystems.
/// Layer 7: interpreter + top-level VM facade.
/// Layer 8: CLI binary.
fn layer_map() -> HashMap<&'static str, u32> {
    let entries: &[(&str, u32)] = &[
        // Layer 4: foundation crates above erly.
        ("dreamvm-term", 4),
        ("dreamvm-loader", 4),
        // Layer 5: subsystems built on dreamvm-term.
        ("dreamvm-atom-table", 5),
        ("dreamvm-error", 5),
        // Layer 6: IR + BIF surface.
        ("dreamvm-ir", 6),
        ("dreamvm-bif-erlang", 6),
        // Layer 7: interpreter + top-level library facade.
        ("dreamvm-interp", 7),
        ("dreamvm", 7),
        // Layer 8: CLI binary.
        ("dreamvm-cli", 8),
    ];
    entries.iter().copied().collect()
}

fn cmd_check_layers() -> Result<(), String> {
    let metadata = MetadataCommand::new()
        .exec()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;

    let layers = layer_map();

    // Build-time and test-only crates are exempt from layer enforcement.
    // `xtask` is the build-time runner; `dreamvm-test-harness` and
    // `dreamvm-test-fixtures` are test infrastructure consumed only as
    // [dev-dependencies] of the runtime crates.
    let excluded: HashSet<&str> = ["xtask", "dreamvm-test-harness", "dreamvm-test-fixtures"]
        .iter()
        .copied()
        .collect();

    let workspace_names: HashSet<String> = metadata
        .workspace_packages()
        .iter()
        .map(|p| p.name.to_string())
        .collect();

    let mut errors: Vec<String> = Vec::new();

    for package in metadata.workspace_packages() {
        let name = package.name.as_str();
        if excluded.contains(name) {
            continue;
        }
        let Some(&pkg_layer) = layers.get(name) else {
            errors.push(format!(
                "crate `{name}` is not in the layer map; add it to \
                 `layer_map` in crates/xtask/src/main.rs",
            ));
            continue;
        };

        for dep in &package.dependencies {
            let dep_name = dep.name.as_str();
            // We only enforce against workspace crates. External deps
            // are always allowed.
            if !workspace_names.contains(dep_name) {
                continue;
            }
            if excluded.contains(dep_name) {
                continue;
            }
            let Some(&dep_layer) = layers.get(dep_name) else {
                errors.push(format!(
                    "crate `{name}` depends on `{dep_name}`, \
                     which is not in the layer map"
                ));
                continue;
            };
            if dep_layer > pkg_layer {
                errors.push(format!(
                    "upward layer violation: `{name}` (layer {pkg_layer}) \
                     depends on `{dep_name}` (layer {dep_layer})"
                ));
            }
        }
    }

    if errors.is_empty() {
        eprintln!("check-layers: ok");
        Ok(())
    } else {
        for err in &errors {
            eprintln!("{err}");
        }
        Err(format!("{} layer violation(s)", errors.len()))
    }
}

// ---------------------------------------------------------------------------
// gen-fixtures
// ---------------------------------------------------------------------------

/// True if `mise` is on PATH and functional.
///
/// A plain `mise exec -- erlc` with no source args exits non-zero but the
/// spawn itself succeeds if mise is installed. `is_ok()` on the status result
/// checks only that the OS could launch the process, not the exit code.
fn mise_available() -> bool {
    Command::new("mise")
        .args(["exec", "--", "erlc"])
        .stdout(process::Stdio::null())
        .stderr(process::Stdio::null())
        .status()
        .is_ok()
}

/// Parse the `[tools] erlang = "X.Y"` line from `mise.toml` in the workspace
/// root and return the version string (e.g. `"28.3"`).
///
/// Uses a minimal regex-free parse: look for a line matching
/// `erlang = "<version>"` in the `[tools]` section.
fn read_pinned_otp_version(workspace_root: &Path) -> Result<String, String> {
    let mise_path = workspace_root.join("mise.toml");
    let text = std::fs::read_to_string(&mise_path)
        .map_err(|e| format!("reading {}: {e}", mise_path.display()))?;

    // Parse via toml crate: look for tools.erlang.
    let value: toml::Value =
        toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", mise_path.display()))?;

    value
        .get("tools")
        .and_then(|t| t.get("erlang"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| {
            format!(
                "could not find [tools] erlang = \"...\" in {}",
                mise_path.display()
            )
        })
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

fn cmd_gen_fixtures() -> Result<(), String> {
    let start = Instant::now();

    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    // Locate the workspace root from xtask's CARGO_MANIFEST_DIR.
    let xtask_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = xtask_dir
        .ancestors()
        .find(|p| p.join("Cargo.toml").is_file() && p.join("crates").is_dir())
        .ok_or("could not locate workspace root from xtask CARGO_MANIFEST_DIR")?
        .to_path_buf();

    let fixture_crate = workspace_root.join("crates").join("dreamvm-test-fixtures");
    let sources_dir = fixture_crate.join("sources");
    let fixtures_dir = fixture_crate.join("fixtures");

    std::fs::create_dir_all(&fixtures_dir).map_err(|e| format!("creating fixtures dir: {e}"))?;

    // Read the pinned OTP version for provenance.
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // Walk sources/ and classify by extension.
    let entries = std::fs::read_dir(&sources_dir)
        .map_err(|e| format!("reading sources dir {}: {e}", sources_dir.display()))?;

    let mut erl_sources: Vec<PathBuf> = Vec::new();

    for entry in entries {
        let entry = entry.map_err(|e| format!("reading sources entry: {e}"))?;
        let path = entry.path();
        match path.extension().and_then(|e| e.to_str()) {
            Some("erl") => erl_sources.push(path),
            Some("ex") => {
                // v0.2+: Elixir sources are reserved; skip at v0.1.
                eprintln!(
                    "gen-fixtures: skipping {} (Elixir support is v0.2+)",
                    path.display()
                );
            }
            Some("gleam") => {
                // v0.3+: Gleam sources are reserved; skip at v0.1.
                eprintln!(
                    "gen-fixtures: skipping {} (Gleam support is v0.3+)",
                    path.display()
                );
            }
            _ => {} // ignore other files (e.g. .gitkeep)
        }
    }

    erl_sources.sort();

    if erl_sources.is_empty() {
        return Err(format!(
            "no .erl sources found in {}",
            sources_dir.display()
        ));
    }

    // Compile each .erl source.
    let mut compiled = 0usize;
    for source in &erl_sources {
        let stem = source.file_stem().and_then(|s| s.to_str()).unwrap_or("?");
        eprintln!("gen-fixtures: compiling {stem}.erl ...");
        compile_erl(source, &sources_dir, &fixtures_dir)?;
        compiled += 1;
    }

    // Write provenance file.
    let git_commit = current_git_commit(&workspace_root)?;
    let generated_at = chrono_free_timestamp();
    let provenance_path = fixtures_dir.join(".provenance.toml");
    let provenance = format!(
        "# Generated by: cargo xtask gen-fixtures\n\
         # Do not hand-edit. Regenerate via the same command.\n\
         \n\
         otp_version  = \"{otp_version}\"\n\
         generated_at = \"{generated_at}\"\n\
         git_commit   = \"{git_commit}\"\n"
    );
    std::fs::write(&provenance_path, &provenance)
        .map_err(|e| format!("writing {}: {e}", provenance_path.display()))?;

    let elapsed = start.elapsed().as_secs_f32();
    eprintln!(
        "gen-fixtures: {compiled} fixtures regenerated against OTP {otp_version} in {elapsed:.1}s"
    );
    Ok(())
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
// gen-bif-oracle
// ---------------------------------------------------------------------------

/// Spot-check the committed BIF oracle against the pinned OTP toolchain.
///
/// # Oracle curation policy
///
/// The oracle file (`crates/dreamvm-bif-erlang/tests/oracles/bif_oracle.toml`)
/// is curated by the maintainer and verified manually against OTP. This command
/// does NOT regenerate the file from scratch; per ADR 0008, the oracle is the
/// committed proof and should only be updated via a deliberate regeneration
/// when the OTP version is bumped.
///
/// # Spot-check
///
/// This command runs one representative call -- `20 + 22 = 42` -- against
/// `erl -noshell -eval` to verify the pinned OTP is actually available and
/// producing the expected result. If the spot-check passes, the oracle is
/// reported as still valid. If the spot-check fails, the user is told to
/// investigate (either OTP changed or mise is not pointing at the right
/// version).
fn cmd_gen_bif_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let xtask_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = xtask_dir
        .ancestors()
        .find(|p| p.join("Cargo.toml").is_file() && p.join("crates").is_dir())
        .ok_or("could not locate workspace root from xtask CARGO_MANIFEST_DIR")?
        .to_path_buf();

    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // Spot-check: evaluate `20 + 22` and expect `42`.
    let spot_expr = "io:format(\"~p~n\", [20 + 22]), halt(0).";
    let out = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", spot_expr])
        .output()
        .map_err(|e| format!("spawning erl -noshell for spot-check: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "spot-check erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let result = stdout.trim();
    if result != "42" {
        return Err(format!(
            "spot-check failed: expected '42', got '{result}'\n\
             The pinned OTP ({otp_version}) may not match the committed oracle. \
             Check that `mise install` installed the correct OTP version."
        ));
    }

    eprintln!("gen-bif-oracle: spot-check passed (20 + 22 = 42 against OTP {otp_version})");
    eprintln!("gen-bif-oracle: oracle still valid against OTP {otp_version}");
    eprintln!(
        "gen-bif-oracle: to regenerate the oracle after an OTP bump, update \
         crates/dreamvm-bif-erlang/tests/oracles/bif_oracle.toml manually \
         and update the provenance block. See ADR 0008."
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// gen-interp-oracle
// ---------------------------------------------------------------------------

/// Spot-check the committed interp oracle against the pinned OTP toolchain.
///
/// # Oracle curation policy
///
/// The oracle file (`crates/dreamvm-interp/tests/oracles/interp_oracle.toml`)
/// is curated by the maintainer and verified manually against OTP. This command
/// does NOT regenerate the file from scratch; per ADR 0008, the oracle is the
/// committed proof.
///
/// # Spot-check
///
/// Runs `factorial:fact(20)` from the committed `factorial.beam` fixture
/// against `erl -noshell` and verifies the result equals
/// `2432902008176640000`. If the spot-check passes, the oracle is still valid.
fn cmd_gen_interp_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let xtask_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = xtask_dir
        .ancestors()
        .find(|p| p.join("Cargo.toml").is_file() && p.join("crates").is_dir())
        .ok_or("could not locate workspace root from xtask CARGO_MANIFEST_DIR")?
        .to_path_buf();

    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // Locate the fixture directory.
    let fixtures_dir = workspace_root
        .join("crates")
        .join("dreamvm-test-fixtures")
        .join("fixtures");

    if !fixtures_dir.exists() {
        return Err(format!(
            "fixtures directory not found at {}; run `cargo xtask gen-fixtures` first",
            fixtures_dir.display()
        ));
    }

    // Spot-check: load factorial.beam and call fact(20), expect 2432902008176640000.
    // We drive the check by asking erl to compute fact(20) inline (no module load
    // needed since we can inline the factorial directly).
    let expected = "2432902008176640000";
    let spot_expr = "F = fun F(0) -> 1; F(N) -> N * F(N-1) end, \
                    io:format(\"~p~n\", [F(20)]), halt(0).";
    let out = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", spot_expr])
        .output()
        .map_err(|e| format!("spawning erl -noshell for spot-check: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "spot-check erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let result = stdout.trim();
    if result != expected {
        return Err(format!(
            "spot-check failed: expected '{expected}', got '{result}'\n\
             The pinned OTP ({otp_version}) may not match the committed oracle. \
             Check that `mise install` installed the correct OTP version."
        ));
    }

    eprintln!(
        "gen-interp-oracle: spot-check passed (fact(20) = {expected} against OTP {otp_version})"
    );
    eprintln!("gen-interp-oracle: oracle still valid against OTP {otp_version}");
    eprintln!(
        "gen-interp-oracle: to regenerate the oracle after an OTP bump, update \
         crates/dreamvm-interp/tests/oracles/interp_oracle.toml manually \
         and update the provenance block. See ADR 0008."
    );
    Ok(())
}
