//! Build, verify, and record the repository's committed `.beam` fixtures.
//!
//! Fixture generation uses the OTP version pinned in `mise.toml`. The cheap
//! checks compare source hashes during normal development; the opt-in deep
//! check recompiles fixtures and compares the resulting bytes.
//!
//! ## Provenance format
//!
//! `fixtures/.provenance.toml` records:
//! - `otp_version`      -- the OTP version used to compile.
//! - `compile_pipeline` -- a fingerprint of the `erlc` flags and scrubbed
//!   environment, plus the pinned Elixir version where a location has `.ex`
//!   sources. A pipeline change invalidates bytes even when the source and
//!   OTP version are unchanged. See [`compile_pipeline_fingerprint`].
//! - `generated_at`     -- ISO-8601 UTC timestamp of last regeneration.
//! - `git_commit`       -- HEAD SHA at generation time.
//! - `[sources]`        -- fixture stem to source SHA-256. This detects a
//!   source edit that has not gone through fixture generation.
//! - `[outputs]`        -- escript-recipe fixture stem to committed `.beam`
//!   SHA-256. This detects committed recipe-output bytes that drifted from the
//!   last recorded state. Locations without an `.escript-fixtures.toml`
//!   manifest have no `[outputs]` section.
//!
//! ## Idempotency
//!
//! Provenance is rewritten (and `.erl` and `.ex` sources recompiled) only when a
//! source SHA-256 (`.erl`, `.ex`, or `.S`), the pinned OTP version, or the compile-pipeline
//! fingerprint changes. `git_commit` is informational and does not trigger a
//! rewrite. Running `gen-fixtures` on a clean tree with no source, OTP, or
//! pipeline changes therefore leaves the worktree unchanged. An OTP pin or
//! compile-pipeline change recompiles the fixtures and updates provenance.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use digest::Digest;
use sha2::Sha256;

use crate::normalize_fixture_paths::{
    cmd_normalize_fixture_paths, otp_init_chunks_with_relative_paths,
};
use crate::oracle::{
    mise_available, mise_in_workspace, read_pinned_tool_version, verify_resolved_otp_version,
};
use crate::workspace::workspace_root;

/// A pair of (sources, outputs) directories the `gen-fixtures` and
/// `check-fixture-provenance` passes operate on.
///
/// `dreamvm-test-support` holds the bulk of the `.erl` fixtures used by tests;
/// runtime and SDK crates with embedded `.beam` modules keep their own
/// `.provenance.toml` so source-hash churn in one does not invalidate another.
struct FixtureLocation {
    /// Display label for diagnostic output.
    label: &'static str,
    /// Directory holding `.erl` (or future `.ex`/`.gleam`) source files.
    sources_dir: PathBuf,
    /// Directory `.beam` artefacts are written to. Also holds
    /// `.provenance.toml`.
    fixtures_dir: PathBuf,
}

/// All `gen-fixtures` / `check-fixture-provenance` source <-> artefact locations.
fn fixture_locations(workspace_root: &Path) -> Vec<FixtureLocation> {
    vec![
        FixtureLocation {
            label: "dreamvm-test-support",
            sources_dir: workspace_root
                .join("crates")
                .join("dreamvm-test-support")
                .join("sources"),
            fixtures_dir: workspace_root
                .join("crates")
                .join("dreamvm-test-support")
                .join("fixtures"),
        },
        FixtureLocation {
            label: "dreamvm-core-exec",
            sources_dir: workspace_root
                .join("crates")
                .join("dreamvm-core-exec")
                .join("sources"),
            fixtures_dir: workspace_root
                .join("crates")
                .join("dreamvm-core-exec")
                .join("fixtures"),
        },
        FixtureLocation {
            label: "dreamvm-host-runtime",
            sources_dir: workspace_root
                .join("crates")
                .join("dreamvm-host-runtime")
                .join("sources"),
            fixtures_dir: workspace_root
                .join("crates")
                .join("dreamvm-host-runtime")
                .join("fixtures"),
        },
        FixtureLocation {
            label: "dreamvm-liveview",
            sources_dir: workspace_root
                .join("crates")
                .join("dreamvm-liveview")
                .join("sources"),
            fixtures_dir: workspace_root
                .join("crates")
                .join("dreamvm-liveview")
                .join("fixtures"),
        },
        FixtureLocation {
            label: "dreamvm-core-jit",
            sources_dir: workspace_root.join("crates/dreamvm-core-jit/tests/fixtures"),
            fixtures_dir: workspace_root.join("crates/dreamvm-core-jit/tests/fixtures"),
        },
        FixtureLocation {
            label: "standalone-erly-inspector",
            sources_dir: workspace_root.join("examples/14-standalone-erly-inspector/fixtures"),
            fixtures_dir: workspace_root.join("examples/14-standalone-erly-inspector/fixtures"),
        },
    ]
}

/// Entry point for `cargo xtask gen-fixtures`.
///
/// Recompiles the committed `.beam` fixtures with the OTP version pinned in
/// `mise.toml` and rewrites each location's `.provenance.toml`. Fixtures whose
/// source hash, OTP version, and compile-pipeline fingerprint are all unchanged
/// are left alone, so a clean tree stays clean; `force` recompiles regardless.
pub fn cmd_gen_fixtures(force: bool) -> Result<(), String> {
    let start = Instant::now();

    let workspace_root = workspace_root()?;
    if !mise_available(&workspace_root) {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let otp_version = verify_resolved_otp_version(&workspace_root)?;

    // Every location is attempted even if an earlier one reports a compile
    // failure: one flaky fixture must not stop the rest of the sweep from
    // regenerating cleanly. Failures are collected and reported together at
    // the end, after every location has had a chance to run.
    let mut compiled_total = 0usize;
    let mut location_failures: Vec<String> = Vec::new();
    for loc in fixture_locations(&workspace_root) {
        match gen_one_location(&loc, &workspace_root, &otp_version, force) {
            Ok(compiled) => compiled_total += compiled,
            Err(e) => location_failures.push(e),
        }
    }

    let elapsed = start.elapsed().as_secs_f32();
    eprintln!(
        "gen-fixtures: {compiled_total} fixture(s) regenerated against OTP {otp_version} in {elapsed:.1}s"
    );

    if location_failures.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "gen-fixtures: {} location(s) had unrecovered compile failures \
             (already-succeeded fixtures elsewhere in the sweep were still written):\n\n{}",
            location_failures.len(),
            location_failures.join("\n\n")
        ))
    }
}

fn gen_one_location(
    loc: &FixtureLocation,
    workspace_root: &Path,
    otp_version: &str,
    force: bool,
) -> Result<usize, String> {
    std::fs::create_dir_all(&loc.fixtures_dir)
        .map_err(|e| format!("creating fixtures dir {}: {e}", loc.fixtures_dir.display()))?;

    // Walk sources/ and classify by extension. `.erl` and `.ex` are compiled;
    // `.S` assembly sources are not compiled here because their `.beam` files
    // are committed separately. They still carry provenance so edits are caught.
    let entries = std::fs::read_dir(&loc.sources_dir)
        .map_err(|e| format!("reading sources dir {}: {e}", loc.sources_dir.display()))?;

    let mut erl_sources: Vec<PathBuf> = Vec::new();
    let mut asm_sources: Vec<PathBuf> = Vec::new();
    let mut ex_sources: Vec<PathBuf> = Vec::new();

    for entry in entries {
        let entry = entry.map_err(|e| format!("reading sources entry: {e}"))?;
        let path = entry.path();
        match path.extension().and_then(|e| e.to_str()) {
            Some("erl") => erl_sources.push(path),
            Some("S") => asm_sources.push(path),
            Some("ex") => ex_sources.push(path),
            Some("gleam") => {
                eprintln!(
                    "gen-fixtures [{label}]: skipping {} (Gleam fixture compilation is unsupported)",
                    path.display(),
                    label = loc.label
                );
            }
            _ => {} // ignore other files (e.g. .gitkeep)
        }
    }

    erl_sources.sort();
    asm_sources.sort();
    ex_sources.sort();

    // Compute each provenance-bearing source hash before compiling. Besides
    // recording provenance, this lets an unchanged run skip compilation.
    // Provenance covers `.erl` plus `.S` assembly sources that have a committed
    // `.beam`; a `.S` source with no matching `.beam` is not recorded (matches
    // refresh-fixture-provenance). When both `.erl` and `.S` exist for a stem,
    // `.erl` wins (it is the compiled source of record).
    let erl_stems: std::collections::HashSet<String> = erl_sources
        .iter()
        .filter_map(|p| p.file_stem().and_then(|s| s.to_str()).map(String::from))
        .collect();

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
    for source in &asm_sources {
        let stem = source
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("?")
            .to_string();
        // `.erl` takes precedence when both exist for the same stem.
        if erl_stems.contains(&stem) {
            continue;
        }
        // Only record `.S` sources that have a committed `.beam`.
        let beam_path = loc.fixtures_dir.join(format!("{stem}.beam"));
        if !beam_path.exists() {
            eprintln!(
                "gen-fixtures [{label}]: skipping {stem}.S provenance (no matching .beam)",
                label = loc.label
            );
            continue;
        }
        let sha256_hex = sha256_of_file(source)?;
        source_hashes.push((stem, sha256_hex));
    }
    let mut ex_stems: Vec<String> = Vec::new();
    for source in &ex_sources {
        let sha256_hex = sha256_of_file(source)?;
        for stem in elixir_modules_in_file(source) {
            source_hashes.push((stem.clone(), sha256_hex.clone()));
            ex_stems.push(stem);
        }
    }

    // Escript-generated fixtures are committed prebuilt and are not recompiled
    // here. Record the combined hash of each
    // recipe's inputs so an edit to the .escript or a base .erl is caught, and
    // so the provenance rewrite below carries the entries forward rather than
    // dropping them and reporting missing provenance. `gen-fixtures`
    // never runs erlc on these, so the special opcodes in the .beam survive.
    for (stem, recipe_dir) in read_escript_fixtures(&loc.fixtures_dir)? {
        let beam_path = loc.fixtures_dir.join(format!("{stem}.beam"));
        if !beam_path.exists() {
            eprintln!(
                "gen-fixtures [{label}]: skipping escript fixture {stem} (no matching .beam)",
                label = loc.label
            );
            continue;
        }
        source_hashes.push((stem, escript_recipe_hash(&recipe_dir)?));
    }

    source_hashes.sort_by(|a, b| a.0.cmp(&b.0));

    if erl_sources.is_empty() && source_hashes.is_empty() {
        return Err(format!(
            "gen-fixtures [{}]: no sources found in {}",
            loc.label,
            loc.sources_dir.display()
        ));
    }

    let provenance_path = loc.fixtures_dir.join(".provenance.toml");
    let existing_hashes = read_existing_source_hashes(&provenance_path);

    let hashes_changed = source_hashes_changed(&existing_hashes, &source_hashes);

    // The commit is recorded whenever another input triggers a rewrite, but it
    // is not itself an input. Otherwise every unrelated commit would dirty all
    // provenance files on the next fixture command.
    let recorded_otp = read_otp_version_from_provenance(&provenance_path);
    let current_commit = current_git_commit(workspace_root)?;

    let otp_changed = recorded_otp.as_deref() != Some(otp_version);

    // A compile-pipeline change (a new erlc flag, a changed env scrub) also
    // invalidates the committed blobs even when the source bytes and OTP version
    // are identical: the bytes the current pipeline emits differ from what is on
    // disk. Treated exactly like an OTP change -- recompile + rewrite provenance.
    // A missing fingerprint (old-format provenance) counts as changed so the
    // field gets populated on the next regen.
    let pipeline_fingerprint = location_pipeline_fingerprint(loc, workspace_root)?;
    let recorded_pipeline = read_pipeline_fingerprint_from_provenance(&provenance_path);
    let pipeline_changed = recorded_pipeline.as_deref() != Some(pipeline_fingerprint.as_str());

    // A source-hash change, an OTP version change, or a compile-pipeline change
    // all require recompilation. A pure OTP/pipeline change with identical source
    // bytes still needs a full recompile (different compiler version or flags ->
    // different .beam bytes). `--force` recompiles unconditionally: the skip
    // logic trusts that committed bytes match the recorded pipeline, and blobs
    // committed BEFORE the pipeline fingerprint existed can be stale without
    // tripping any trigger (found the day a sibling source change recompiled a
    // crate and rewrote three untouched fixtures).
    let missing_beam = erl_sources.iter().any(|source| {
        source
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|stem| !loc.fixtures_dir.join(format!("{stem}.beam")).exists())
    }) || ex_stems
        .iter()
        .any(|stem| !loc.fixtures_dir.join(format!("{stem}.beam")).exists());
    let need_compile = force || hashes_changed || otp_changed || pipeline_changed || missing_beam;

    let mut compiled = 0usize;
    // Sources that failed to compile even after retrying transient errors.
    // Their committed `.beam` is left exactly as it was -- `compile_erl`
    // never touches `dest_beam` until the replacement is fully built, so a
    // failed source simply carries forward its existing bytes untouched.
    let mut failed: Vec<(String, String)> = Vec::new();
    if need_compile {
        // Recompile every .erl source because either the OTP compiler changed
        // (otp_changed) or at least one source hash changed. When sources are
        // identical and OTP is unchanged, skip compilation entirely, which
        // makes a no-op gen-fixtures run produce zero git diff. A single
        // source's failure does not stop the rest of the location from
        // compiling. Ordinary sources share one erlc invocation; fixtures
        // whose filename differs from their declared module retain the
        // individual temporary-copy path.
        if !erl_sources.is_empty() {
            let (batch_sources, individual_sources) = partition_erl_sources(&erl_sources)?;
            if !batch_sources.is_empty() {
                eprintln!(
                    "gen-fixtures [{label}]: compiling {} ordinary source(s) in one batch ...",
                    batch_sources.len(),
                    label = loc.label
                );
                match compile_erl_batch_with_retry(
                    &batch_sources,
                    &loc.sources_dir,
                    &loc.fixtures_dir,
                ) {
                    Ok(()) => compiled += batch_sources.len(),
                    Err(batch_error) => {
                        eprintln!(
                            "gen-fixtures [{label}]: batch compile failed; retrying each source \
                             independently to preserve failure isolation: {batch_error}",
                            label = loc.label
                        );
                        compile_erl_individually(
                            &batch_sources,
                            &loc.sources_dir,
                            &loc.fixtures_dir,
                            loc.label,
                            &mut compiled,
                            &mut failed,
                        );
                    }
                }
            }
            compile_erl_individually(
                &individual_sources,
                &loc.sources_dir,
                &loc.fixtures_dir,
                loc.label,
                &mut compiled,
                &mut failed,
            );
        }
        for source in &ex_sources {
            eprintln!(
                "gen-fixtures [{label}]: compiling {} ...",
                source.display(),
                label = loc.label
            );
            match compile_ex(source, workspace_root, &loc.fixtures_dir) {
                Ok(modules) => compiled += modules,
                Err(e) => {
                    let name = source.file_name().unwrap_or_default().to_string_lossy();
                    failed.push((name.into_owned(), e));
                }
            }
        }
    } else {
        eprintln!(
            "gen-fixtures [{label}]: sources and OTP unchanged -- skipping recompilation",
            label = loc.label
        );
    }

    // Only bless provenance when every source in this location compiled.
    // Writing provenance for a location with a failed source would record
    // the CURRENT source hash against a `.beam` that still holds the OLD
    // bytes (the failed source was never touched), silently claiming the
    // fixture is current when it is stale. Leaving provenance alone means
    // the next `gen-fixtures` run sees "hashes changed" again and retries.
    let provenance_stale = need_compile && failed.is_empty();

    if provenance_stale {
        let git_commit = current_commit;
        let generated_at = chrono_free_timestamp();

        let mut sources_section = String::new();
        for (stem, hash) in &source_hashes {
            sources_section.push_str(&hash_table_entry(stem, hash)?);
        }
        let outputs_section = outputs_section(&escript_output_hashes(loc)?)?;

        let provenance = format!(
            "# Generated by: cargo xtask gen-fixtures\n\
             # Do not hand-edit. Regenerate via the same command.\n\
             # compile_pipeline fingerprints the compiler settings (erlc flags,\n\
             # scrubbed env, and the Elixir version when there are .ex sources)\n\
             # so changed compiler inputs are caught without recompiling.\n\
             # [sources] records the SHA-256 of each .erl / .S source file and\n\
             # of each .ex adapter file (under every module stem compiled from\n\
             # it) so changed source inputs are detected without re-running the\n\
             # OTP compiler.\n\
             # [outputs] records the SHA-256 of each escript-recipe .beam so committed\n\
             # recipe-output bytes that drifted from the last recorded state are caught.\n\
             \n\
             otp_version      = \"{otp_version}\"\n\
             compile_pipeline = \"{pipeline_fingerprint}\"\n\
             generated_at     = \"{generated_at}\"\n\
             git_commit       = \"{git_commit}\"\n\
             \n\
             [sources]\n\
             {sources_section}\
             {outputs_section}"
        );
        std::fs::write(&provenance_path, &provenance)
            .map_err(|e| format!("writing {}: {e}", provenance_path.display()))?;
        let reason = if force {
            "forced rebuild"
        } else if hashes_changed {
            "source hashes changed"
        } else if otp_changed {
            "OTP version changed"
        } else {
            "compile pipeline changed"
        };
        eprintln!(
            "gen-fixtures [{label}]: provenance updated ({reason})",
            label = loc.label
        );
    } else if need_compile {
        eprintln!(
            "gen-fixtures [{label}]: provenance left as-is ({} fixture(s) failed to compile)",
            failed.len(),
            label = loc.label
        );
    } else {
        eprintln!(
            "gen-fixtures [{label}]: provenance unchanged (sources and OTP match)",
            label = loc.label
        );
    }

    if failed.is_empty() {
        Ok(compiled)
    } else {
        let details = failed
            .iter()
            .map(|(source, e)| format!("  {source}: {e}"))
            .collect::<Vec<_>>()
            .join("\n");
        Err(format!(
            "gen-fixtures [{}]: {} fixture(s) failed to compile (committed .beam files left \
             untouched; {} other fixture(s) in this location compiled and were written):\n{details}",
            loc.label,
            failed.len(),
            compiled
        ))
    }
}

// Serialize the key as TOML rather than treating dots as table separators.
fn hash_table_entry(stem: &str, hash: &str) -> Result<String, String> {
    toml::to_string(&HashMap::from([(stem, hash)]))
        .map_err(|error| format!("serializing fixture hash entry: {error}"))
}

/// Render the provenance `[outputs]` section; empty when the location has no
/// escript-recipe fixtures (the same condition under which `check` skips
/// output verification).
fn outputs_section(outputs: &[(String, String)]) -> Result<String, String> {
    let mut section = String::new();
    if outputs.is_empty() {
        return Ok(section);
    }
    section.push_str("\n[outputs]\n");
    for (stem, hash) in outputs {
        section.push_str(&hash_table_entry(stem, hash)?);
    }
    Ok(section)
}

/// Compute the SHA-256 of a file's bytes and return it as a lowercase hex string.
///
/// Source hashes in `.provenance.toml` detect stale `.beam` files without
/// running the OTP compiler.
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
    read_existing_hash_table(provenance_path, "sources")
}

/// Read a `stem -> sha256_hex` table (such as `[sources]` or `[outputs]`)
/// from an existing `.provenance.toml` file.
///
/// Same best-effort contract as [`read_existing_source_hashes`]: a missing
/// file, unparsable TOML, or absent table yields an empty map.
fn read_existing_hash_table(provenance_path: &Path, table: &str) -> HashMap<String, String> {
    let text = match std::fs::read_to_string(provenance_path) {
        Ok(t) => t,
        Err(_) => return HashMap::new(),
    };
    let parsed: toml::Value = match toml::from_str(&text) {
        Ok(v) => v,
        Err(_) => return HashMap::new(),
    };
    let entries = match parsed.get(table).and_then(|v| v.as_table()) {
        Some(t) => t,
        None => return HashMap::new(),
    };
    entries
        .iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
        .collect()
}

/// Hash the committed `.beam` output of every escript-recipe fixture.
///
/// Returns `(stem, sha256_hex)` pairs recorded in the provenance `[outputs]`
/// table, so `check-fixture-provenance` can detect committed recipe outputs
/// whose bytes drifted from the last recorded state. Stems without a
/// committed `.beam` are skipped, mirroring the `[sources]` handling.
fn escript_output_hashes(loc: &FixtureLocation) -> Result<Vec<(String, String)>, String> {
    let mut outputs: Vec<(String, String)> = Vec::new();
    for (stem, _) in read_escript_fixtures(&loc.fixtures_dir)? {
        let beam_path = loc.fixtures_dir.join(format!("{stem}.beam"));
        if !beam_path.exists() {
            continue;
        }
        outputs.push((stem, sha256_of_file(&beam_path)?));
    }
    outputs.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(outputs)
}

/// Recompile committed Erlang fixtures and compare the resulting bytes.
///
/// This is the read-only counterpart to [`cmd_gen_fixtures`]. It uses the
/// same pinned compiler, flags, working directory, and scrubbed environment,
/// but writes into temporary directories. An empty `filters` slice checks the
/// whole corpus. Otherwise, each entry selects one fixture stem.
pub fn cmd_verify_fixtures_deep(filters: &[String]) -> Result<(), String> {
    let workspace_root = workspace_root()?;
    if !mise_available(&workspace_root) {
        return Err(
            "mise not found on PATH; verify-fixtures-deep needs the pinned OTP toolchain. \
             Install it with `mise install`, then retry."
                .to_string(),
        );
    }

    let otp_version = verify_resolved_otp_version(&workspace_root)?;
    let requested: HashSet<&str> = filters.iter().map(String::as_str).collect();
    let mut found: HashSet<String> = HashSet::new();
    let mut mismatches = Vec::new();
    let mut checked = 0usize;

    for loc in fixture_locations(&workspace_root) {
        let generated = tempfile::tempdir()
            .map_err(|e| format!("creating temporary fixture output for {}: {e}", loc.label))?;
        let entries = std::fs::read_dir(&loc.sources_dir)
            .map_err(|e| format!("reading {}: {e}", loc.sources_dir.display()))?;
        let mut sources = Vec::new();
        for entry in entries {
            let path = entry
                .map_err(|e| format!("reading {} entry: {e}", loc.sources_dir.display()))?
                .path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("erl") {
                sources.push(path);
            }
        }
        sources.sort();

        let mut selected_sources = Vec::new();
        for source in sources {
            let stem = source
                .file_stem()
                .and_then(|stem| stem.to_str())
                .ok_or_else(|| format!("source has no UTF-8 stem: {}", source.display()))?;
            if !requested.is_empty() && !requested.contains(stem) {
                continue;
            }
            found.insert(stem.to_string());
            selected_sources.push(source);
        }

        let (batch_sources, individual_sources) = partition_erl_sources(&selected_sources)?;
        if !batch_sources.is_empty() {
            compile_erl_batch(&batch_sources, &loc.sources_dir, generated.path())?;
        }
        for source in individual_sources {
            compile_erl(&source, &loc.sources_dir, generated.path())?;
        }

        for source in selected_sources {
            let stem = source
                .file_stem()
                .and_then(|stem| stem.to_str())
                .expect("selected source stems were validated");
            let generated_beam = generated.path().join(format!("{stem}.beam"));
            let committed_beam = loc.fixtures_dir.join(format!("{stem}.beam"));
            let generated_bytes = std::fs::read(&generated_beam)
                .map_err(|e| format!("reading generated {}: {e}", generated_beam.display()))?;
            let committed_bytes = match std::fs::read(&committed_beam) {
                Ok(bytes) => bytes,
                Err(e) => {
                    mismatches.push(format!(
                        "MISSING [{}]: {} ({e})",
                        loc.label,
                        committed_beam.display()
                    ));
                    continue;
                }
            };

            if let Some((committed_hash, generated_hash)) =
                fixture_byte_mismatch(&committed_bytes, &generated_bytes)
            {
                mismatches.push(format!(
                    "BYTE MISMATCH [{}]: {stem}.beam\n  committed: {committed_hash}\n  generated: {generated_hash}",
                    loc.label
                ));
            } else {
                eprintln!("verify-fixtures-deep [{}]: ok  {stem}", loc.label);
                checked += 1;
            }
        }
    }

    let mut missing_filters = requested
        .iter()
        .filter(|stem| !found.contains(**stem))
        .copied()
        .collect::<Vec<_>>();
    missing_filters.sort();
    if !missing_filters.is_empty() {
        return Err(format!(
            "verify-fixtures-deep: unknown fixture stem(s): {}",
            missing_filters.join(", ")
        ));
    }

    if mismatches.is_empty() {
        eprintln!(
            "verify-fixtures-deep: all {checked} selected fixture(s) byte-match OTP {otp_version} -- ok"
        );
        Ok(())
    } else {
        for mismatch in &mismatches {
            eprintln!("{mismatch}");
        }
        Err(format!(
            "verify-fixtures-deep: {} fixture(s) differ; regenerate with \
             `cargo xtask gen-fixtures --force` and review every changed blob",
            mismatches.len()
        ))
    }
}

fn fixture_byte_mismatch(committed: &[u8], generated: &[u8]) -> Option<(String, String)> {
    (committed != generated).then(|| (sha256_of_bytes(committed), sha256_of_bytes(generated)))
}

/// Verify each committed `fixtures/otp/<mod>.beam` against the copy in the
/// `mise.toml`-pinned OTP installation.
///
/// ## Purpose
///
/// The OTP modules are copied from the pinned OTP install. Unlike user-written
/// fixtures, they have no source in `sources/` for `check-fixture-provenance`
/// to hash. If `mise.toml` is bumped to a new OTP version
/// without re-copying these `.beam` files, DREAM would be testing against the
/// wrong reference -- a silent OTP-version drift, exactly what
/// ecosystem-citizenship.md forbids.
///
/// ## What it checks
///
/// Resolve every `otp/<mod>` fixture through one pinned `erl -noshell`
/// invocation, then read and compare both copies. For `init.beam`, compare
/// the same chunks after normalizing build paths in the metadata. Any other
/// mismatch or a module the pinned OTP cannot locate is an error.
///
/// Requires the pinned OTP toolchain (mise); errors with a clear message if
/// mise is unavailable.
pub fn cmd_verify_otp_fixtures() -> Result<(), String> {
    let workspace_root = workspace_root()?;
    if !mise_available(&workspace_root) {
        return Err(
            "mise not found on PATH; verify-otp-fixtures needs the pinned \
             OTP toolchain to locate the reference .beam files. Install via \
             https://mise.jdx.dev/ then run `mise install`."
                .to_string(),
        );
    }

    let otp_version = verify_resolved_otp_version(&workspace_root)?;
    let otp_dir = workspace_root
        .join("crates")
        .join("dreamvm-test-support")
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

    let locations = resolve_otp_module_locations(&workspace_root, &modules)?;

    let mut mismatches: Vec<String> = Vec::new();
    let mut ok_count = 0usize;
    for (module, location) in modules.iter().zip(locations) {
        let committed_path = otp_dir.join(format!("{module}.beam"));
        let which = match location {
            OtpModuleLocation::Path(path) => path,
            OtpModuleLocation::Unavailable(value) => {
                mismatches.push(format!(
                    "{module}: not found in pinned OTP {otp_version} \
                     (code:which returned {value:?})"
                ));
                continue;
            }
        };

        let pinned_bytes = match std::fs::read(&which) {
            Ok(b) => b,
            Err(e) => {
                mismatches.push(format!("{module}: reading pinned {which}: {e}"));
                continue;
            }
        };
        let committed_bytes = std::fs::read(&committed_path)
            .map_err(|e| format!("reading committed {}: {e}", committed_path.display()))?;

        if pinned_bytes == committed_bytes
            || (module == "init"
                && otp_init_chunks_with_relative_paths(&pinned_bytes)?
                    == otp_init_chunks_with_relative_paths(&committed_bytes)?)
        {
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

const OTP_MODULE_LOCATIONS_EVAL: &str = concat!(
    "lists:foreach(fun(Name) -> ",
    "Module = list_to_atom(Name), ",
    "case code:which(Module) of ",
    "Path when is_list(Path) -> io:put_chars([Name, 0, \"path\", 0, Path, 0]); ",
    "preloaded -> Path = filename:join(code:lib_dir(erts, ebin), Name ++ \".beam\"), ",
    "io:put_chars([Name, 0, \"path\", 0, Path, 0]); ",
    "Other -> io:put_chars([Name, 0, \"other\", 0, ",
    "io_lib:format(\"~tp\", [Other]), 0]) ",
    "end end, init:get_plain_arguments()), halt()."
);

#[derive(Debug, Eq, PartialEq)]
enum OtpModuleLocation {
    Path(String),
    Unavailable(String),
}

fn resolve_otp_module_locations(
    workspace_root: &Path,
    modules: &[String],
) -> Result<Vec<OtpModuleLocation>, String> {
    let mut command = mise_in_workspace(workspace_root);
    command
        .args([
            "exec",
            "--",
            "erl",
            "-noshell",
            "-eval",
            OTP_MODULE_LOCATIONS_EVAL,
            "-extra",
        ])
        .args(modules);

    let out = command
        .output()
        .map_err(|e| format!("spawning erl for batched code:which/1 lookup: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "batched erl code:which/1 lookup exited {}: {}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    parse_otp_module_locations(modules, &out.stdout)
}

fn parse_otp_module_locations(
    modules: &[String],
    transcript: &[u8],
) -> Result<Vec<OtpModuleLocation>, String> {
    let payload = transcript
        .strip_suffix(&[0])
        .ok_or_else(|| "batched code:which/1 transcript is not NUL-terminated".to_string())?;
    let fields: Vec<&[u8]> = payload.split(|byte| *byte == 0).collect();
    let expected_fields = modules.len() * 3;
    if fields.len() != expected_fields {
        return Err(format!(
            "batched code:which/1 transcript has {} fields; expected {expected_fields}",
            fields.len()
        ));
    }

    let mut locations = Vec::with_capacity(modules.len());
    for (module, fields) in modules.iter().zip(fields.as_chunks::<3>().0) {
        let returned_module = std::str::from_utf8(fields[0])
            .map_err(|e| format!("code:which/1 returned a non-UTF-8 module name: {e}"))?;
        if returned_module != module {
            return Err(format!(
                "batched code:which/1 transcript returned module {returned_module:?}; \
                 expected {module:?}"
            ));
        }

        let kind = std::str::from_utf8(fields[1])
            .map_err(|e| format!("code:which/1 returned a non-UTF-8 result kind: {e}"))?;
        let value = std::str::from_utf8(fields[2])
            .map_err(|e| format!("code:which/1 returned a non-UTF-8 value for {module}: {e}"))?
            .to_string();
        locations.push(match kind {
            "path" => OtpModuleLocation::Path(value),
            "other" => OtpModuleLocation::Unavailable(value),
            other => {
                return Err(format!(
                    "batched code:which/1 transcript returned unknown kind {other:?} \
                     for {module}"
                ));
            }
        });
    }
    Ok(locations)
}

/// The erlc options applied to EVERY fixture compilation, in order. Single
/// source of truth: the batch, single-source, and mismatched-module paths pass
/// these to erlc, and [`compile_pipeline_fingerprint`] hashes them into
/// provenance. Add or remove a flag here and the fingerprint changes, so
/// `check-fixture-provenance` fails until `gen-fixtures` regenerates the blobs
/// against the new pipeline.
///
/// - `+deterministic` tells erlc to zero out cwd, source path, and
///   compile-options in the `CInf` chunk so identical sources + identical OTP
///   produce identical bytes regardless of where they were compiled.
const ERLC_FIXTURE_OPTS: &[&str] = &["+deterministic"];

/// Public user-facing Erlang modules that additionally get `+debug_info` so
/// `h(Module)`, `Code.fetch_docs/1`, and `Code.Typespec.fetch_specs/1` work
/// from the BEAM shell and Elixir tooling.
const ERLC_PUBLIC_DEBUG_INFO_OPT: &str = "+debug_info";
const ERLC_PUBLIC_DEBUG_INFO_MODULES: &[&str] = &[
    "dreamvm",
    "dreamvm_native",
    "dreamvm_grain",
    "dreamvm_sim",
    "dreamvm_debug",
];

/// Environment variables scrubbed from the erlc subprocess before every
/// fixture compilation. They are honoured by `erlc` and would silently perturb
/// output across machines if set, so removing them is part of the deterministic
/// pipeline -- and thus part of the fingerprint recorded in provenance.
const ERLC_SCRUBBED_ENV: &[&str] = &["ERL_AFLAGS", "ERL_FLAGS", "ERLC_EMULATOR"];

/// A stable, human-readable fingerprint of the erlc compile pipeline: the exact
/// flags passed to erlc plus the environment variables scrubbed from its
/// subprocess. Recorded in `.provenance.toml` as `compile_pipeline` so
/// `check-fixture-provenance` can detect a stale committed `.beam` whose SOURCE
/// is unchanged but whose bytes no longer match the current pipeline (e.g. a
/// compile-flag change with no OTP-version bump -- the exact drift that bit when
/// `+deterministic` was first added).
///
/// The string is intentionally readable rather than a hash: a diff of two
/// provenance files shows precisely which part of the pipeline changed.
fn compile_pipeline_fingerprint() -> String {
    format!(
        "erlc-opts=[{}];scrub-env=[{}]",
        ERLC_FIXTURE_OPTS.join(","),
        ERLC_SCRUBBED_ENV.join(","),
    )
}

/// Adds scoped compiler settings only for locations with matching sources.
fn location_pipeline_fingerprint(
    loc: &FixtureLocation,
    workspace_root: &Path,
) -> Result<String, String> {
    let mut fingerprint = compile_pipeline_fingerprint();
    let mut has_elixir = false;
    let mut debug_modules = Vec::new();
    let entries = std::fs::read_dir(&loc.sources_dir)
        .map_err(|e| format!("reading sources dir {}: {e}", loc.sources_dir.display()))?;
    for entry in entries {
        let path = entry
            .map_err(|e| format!("reading sources entry: {e}"))?
            .path();
        match path.extension().and_then(|ext| ext.to_str()) {
            Some("ex") => has_elixir = true,
            Some("erl") => {
                if let Some(module) = path.file_stem().and_then(|stem| stem.to_str())
                    && ERLC_PUBLIC_DEBUG_INFO_MODULES.contains(&module)
                {
                    debug_modules.push(module.to_owned());
                }
            }
            _ => {}
        }
    }
    if !debug_modules.is_empty() {
        debug_modules.sort();
        fingerprint.push_str(&format!(
            ";erlc-scoped-opts=[{ERLC_PUBLIC_DEBUG_INFO_OPT}:{}]",
            debug_modules.join(",")
        ));
    }
    if has_elixir {
        let elixir = read_pinned_tool_version(workspace_root, "elixir")?;
        fingerprint.push_str(&format!(
            ";elixir={elixir};elixirc-scrub-env=[{}]",
            ELIXIRC_SCRUBBED_ENV.join(",")
        ));
    }
    Ok(fingerprint)
}

fn partition_erl_sources(sources: &[PathBuf]) -> Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
    let mut batch = Vec::new();
    let mut individual = Vec::new();
    for source in sources {
        let stem = source
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or_else(|| format!("source has no UTF-8 stem: {}", source.display()))?;
        let source_text = std::fs::read_to_string(source).map_err(|e| {
            format!(
                "reading {} for module-name extraction: {e}",
                source.display()
            )
        })?;
        if extract_module_name(&source_text).as_deref() == Some(stem) {
            batch.push(source.clone());
        } else {
            individual.push(source.clone());
        }
    }
    Ok((batch, individual))
}

/// Attempts a single fixture compile may make before giving up. Only a
/// transient `mise exec -- erlc` spawn failure (the process could not even be
/// launched -- observed under host load) is retried; a real compiler error is
/// reported on the first attempt, since retrying will not fix a syntax error.
const MAX_COMPILE_ATTEMPTS: u32 = 3;

/// True when `err` (a [`compile_erl`] error string) is a transient spawn
/// failure rather than a genuine `erlc` diagnostic. Matches the two
/// `"spawning erlc"` formats produced when [`Command::output`] itself fails
/// (process could not be launched), as distinct from `erlc` launching fine
/// and reporting a compile error.
fn is_transient_spawn_failure(err: &str) -> bool {
    err.contains("spawning erlc")
}

fn compile_erl_batch_with_retry(
    source_paths: &[PathBuf],
    sources_dir: &Path,
    out_dir: &Path,
) -> Result<(), String> {
    for attempt in 1..=MAX_COMPILE_ATTEMPTS {
        match compile_erl_batch(source_paths, sources_dir, out_dir) {
            Ok(()) => return Ok(()),
            Err(e) if attempt < MAX_COMPILE_ATTEMPTS && is_transient_spawn_failure(&e) => {
                eprintln!(
                    "gen-fixtures: transient erlc batch spawn failure \
                     (attempt {attempt}/{MAX_COMPILE_ATTEMPTS}), retrying: {e}"
                );
                std::thread::sleep(Duration::from_millis(200 * u64::from(attempt)));
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!("the loop always returns on its final attempt")
}

/// [`compile_erl`], retrying a bounded number of times when the failure looks
/// like a transient `mise exec -- erlc` spawn error. Used by `gen-fixtures`
/// so one flaky invocation does not sacrifice an otherwise-healthy fixture.
fn compile_erl_with_retry(
    source_path: &Path,
    sources_dir: &Path,
    out_dir: &Path,
) -> Result<(), String> {
    for attempt in 1..=MAX_COMPILE_ATTEMPTS {
        match compile_erl(source_path, sources_dir, out_dir) {
            Ok(()) => return Ok(()),
            Err(e) if attempt < MAX_COMPILE_ATTEMPTS && is_transient_spawn_failure(&e) => {
                eprintln!(
                    "gen-fixtures: transient erlc spawn failure for {} \
                     (attempt {attempt}/{MAX_COMPILE_ATTEMPTS}), retrying: {e}",
                    source_path.display()
                );
                std::thread::sleep(Duration::from_millis(200 * u64::from(attempt)));
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!("the loop always returns on its final attempt")
}

fn compile_erl_individually(
    source_paths: &[PathBuf],
    sources_dir: &Path,
    out_dir: &Path,
    label: &str,
    compiled: &mut usize,
    failed: &mut Vec<(String, String)>,
) {
    for source in source_paths {
        let stem = source.file_stem().and_then(|s| s.to_str()).unwrap_or("?");
        eprintln!("gen-fixtures [{label}]: compiling {stem}.erl ...");
        match compile_erl_with_retry(source, sources_dir, out_dir) {
            Ok(()) => *compiled += 1,
            Err(e) => {
                eprintln!(
                    "gen-fixtures [{label}]: {stem}.erl failed to compile; \
                     its committed .beam is left untouched: {e}"
                );
                failed.push((format!("{stem}.erl"), e));
            }
        }
    }
}

/// Compile ordinary fixtures through one `erlc` process and atomically place
/// every resulting beam after the compiler succeeds.
fn compile_erl_batch(
    source_paths: &[PathBuf],
    sources_dir: &Path,
    out_dir: &Path,
) -> Result<(), String> {
    if source_paths.is_empty() {
        return Ok(());
    }

    let tmp = tempfile::tempdir().map_err(|e| format!("creating tempdir for erlc batch: {e}"))?;
    let mut file_names = Vec::with_capacity(source_paths.len());
    let mut stems = Vec::with_capacity(source_paths.len());
    for source in source_paths {
        file_names.push(
            source
                .file_name()
                .ok_or_else(|| format!("source has no filename: {}", source.display()))?,
        );
        stems.push(
            source
                .file_stem()
                .and_then(|stem| stem.to_str())
                .ok_or_else(|| format!("source has no UTF-8 stem: {}", source.display()))?,
        );
    }

    let (pub_names, priv_names): (Vec<_>, Vec<_>) = file_names
        .iter()
        .zip(stems.iter())
        .partition(|(_, stem)| ERLC_PUBLIC_DEBUG_INFO_MODULES.contains(stem));

    // Compile public modules with +debug_info for Docs/Dbgi chunks.
    if !pub_names.is_empty() {
        let mut pub_cmd = Command::new("mise");
        pub_cmd
            .arg("exec")
            .arg("--")
            .arg("erlc")
            .args(ERLC_FIXTURE_OPTS)
            .arg(ERLC_PUBLIC_DEBUG_INFO_OPT)
            .arg("-o")
            .arg(tmp.path())
            .args(pub_names.iter().map(|(f, _)| f))
            .current_dir(sources_dir);
        for var in ERLC_SCRUBBED_ENV {
            pub_cmd.env_remove(var);
        }
        let pub_out = pub_cmd
            .output()
            .map_err(|e| format!("spawning erlc batch (public +debug_info): {e}"))?;
        if !pub_out.status.success() {
            return Err(format!(
                "erlc batch (public +debug_info) failed:\n{}",
                String::from_utf8_lossy(&pub_out.stderr)
            ));
        }
    }

    if !priv_names.is_empty() {
        let mut cmd = Command::new("mise");
        cmd.arg("exec")
            .arg("--")
            .arg("erlc")
            .args(ERLC_FIXTURE_OPTS)
            .arg("-o")
            .arg(tmp.path())
            .args(priv_names.iter().map(|(f, _)| f))
            .current_dir(sources_dir);
        for var in ERLC_SCRUBBED_ENV {
            cmd.env_remove(var);
        }
        let out = cmd
            .output()
            .map_err(|e| format!("spawning erlc batch: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "erlc batch failed for {} source(s):\n{}",
                source_paths.len(),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }

    for stem in stems {
        let tmp_beam = tmp.path().join(format!("{stem}.beam"));
        let dest_beam = out_dir.join(format!("{stem}.beam"));
        atomic_place_beam(&tmp_beam, &dest_beam)?;
    }
    Ok(())
}

/// Compiler settings `elixirc` reads from the environment, on top of the
/// emulator flags `erlc` shares.
const ELIXIRC_SCRUBBED_ENV: &[&str] = &["ELIXIR_ERL_OPTIONS", "ERL_COMPILER_OPTIONS"];

/// Compile one `.ex` file with the pinned `elixirc` and place every module it
/// defines in `out_dir`, returning how many there were.
///
/// The committed beams stay untouched until the compiler has succeeded, its
/// output matches the modules the source declares, and the builder's source
/// path has been rewritten to the one inside the repository.
fn compile_ex(source: &Path, workspace_root: &Path, out_dir: &Path) -> Result<usize, String> {
    let source_rel = source
        .strip_prefix(workspace_root)
        .ok()
        .and_then(Path::to_str)
        .ok_or_else(|| format!("{} is not inside the workspace", source.display()))?;
    let tmp = tempfile::tempdir()
        .map_err(|e| format!("creating tempdir for {}: {e}", source.display()))?;

    let mut cmd = mise_in_workspace(workspace_root);
    cmd.args(["exec", "--", "elixirc", "-o"])
        .arg(tmp.path())
        .arg(source);
    for var in ERLC_SCRUBBED_ENV.iter().chain(ELIXIRC_SCRUBBED_ENV) {
        cmd.env_remove(var);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("spawning elixirc for {}: {e}", source.display()))?;
    if !out.status.success() {
        return Err(format!(
            "elixirc failed for {}:\n{}{}",
            source.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr).trim_end()
        ));
    }

    let modules = elixir_modules_in_file(source);
    verify_elixir_outputs(&modules, tmp.path())?;
    let beams: Vec<String> = modules.iter().map(|m| format!("{m}.beam")).collect();
    for beam in &beams {
        let path = tmp.path().join(beam).to_string_lossy().into_owned();
        cmd_normalize_fixture_paths(&[path, source_rel.to_string()])?;
    }
    for beam in &beams {
        atomic_place_beam(&tmp.path().join(beam), &out_dir.join(beam))?;
    }
    Ok(beams.len())
}

/// Require `dir` to hold exactly one beam per module in `declared`.
fn verify_elixir_outputs(declared: &[String], dir: &Path) -> Result<(), String> {
    let mut produced = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| format!("reading {}: {e}", dir.display()))? {
        let path = entry
            .map_err(|e| format!("reading {}: {e}", dir.display()))?
            .path();
        if path.extension().is_some_and(|ext| ext == "beam") {
            produced.push(
                path.file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    produced.sort();
    let mut declared = declared.to_vec();
    declared.sort();
    if declared.is_empty() || produced != declared {
        return Err(format!(
            "elixirc produced {produced:?}, but the source's top-level modules are {declared:?}"
        ));
    }
    Ok(())
}

/// Move `src` (freshly compiled, e.g. into a scratch tempdir) to `dest` via a
/// same-directory temp file plus an atomic rename, so a crash or transient
/// failure partway through never leaves `dest` deleted or half-written.
/// `dest`'s previous bytes, if any, are untouched until the rename succeeds --
/// there is no window where `dest` is missing or truncated.
///
/// The temp file is created in `dest`'s own directory (not `src`'s) so the
/// final rename is guaranteed same-filesystem and therefore atomic; renaming
/// straight from `src` would risk an EXDEV cross-device error if `src` lives
/// on a different filesystem (e.g. `TMPDIR` outside the fixtures tree).
fn atomic_place_beam(src: &Path, dest: &Path) -> Result<(), String> {
    let out_dir = dest
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", dest.display()))?;
    let bytes = std::fs::read(src).map_err(|e| format!("reading {}: {e}", src.display()))?;

    let mut staged = tempfile::NamedTempFile::new_in(out_dir)
        .map_err(|e| format!("creating swap tempfile in {}: {e}", out_dir.display()))?;
    staged
        .write_all(&bytes)
        .and_then(|()| staged.flush())
        .map_err(|e| format!("writing swap tempfile for {}: {e}", dest.display()))?;

    staged
        .persist(dest)
        .map_err(|e| format!("swapping {} into place: {}", dest.display(), e.error))?;
    Ok(())
}

/// Compile a single `.erl` file, landing its `.beam` in `out_dir` via
/// `mise exec -- erlc`.
///
/// The compilation is run with `sources_dir` as the working directory so
/// that the source path passed to erlc is a simple filename, which keeps
/// error messages clean. `erlc` itself is always pointed at a scratch
/// tempdir, never at `out_dir` directly -- the result is placed into
/// `out_dir` only via [`atomic_place_beam`], so a committed fixture is never
/// deleted, truncated, or partially overwritten by a failed or interrupted
/// compile.
///
/// Determinism is enforced via the shared [`ERLC_FIXTURE_OPTS`] flags and the
/// [`ERLC_SCRUBBED_ENV`] environment scrub -- both fingerprinted into provenance
/// by [`compile_pipeline_fingerprint`]. `+deterministic` also means the bytes
/// erlc produces do not depend on which directory it was told to write into,
/// so routing through a tempdir changes nothing about the compiled output.
fn compile_erl(source_path: &Path, sources_dir: &Path, out_dir: &Path) -> Result<(), String> {
    let file_name = source_path
        .file_name()
        .ok_or_else(|| format!("source has no filename: {}", source_path.display()))?;
    let stem = source_path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("source has no stem: {}", source_path.display()))?;

    let tmp = tempfile::tempdir()
        .map_err(|e| format!("creating tempdir for {}: {e}", source_path.display()))?;

    let mut cmd = Command::new("mise");
    cmd.arg("exec")
        .arg("--")
        .arg("erlc")
        .args(ERLC_FIXTURE_OPTS);
    if ERLC_PUBLIC_DEBUG_INFO_MODULES.contains(&stem) {
        cmd.arg(ERLC_PUBLIC_DEBUG_INFO_OPT);
    }
    cmd.arg("-o")
        .arg(tmp.path())
        .arg(file_name)
        .current_dir(sources_dir);
    for var in ERLC_SCRUBBED_ENV {
        cmd.env_remove(var);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("spawning erlc for {}: {e}", source_path.display()))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);

        // A versioned fixture may use a distinct source stem while declaring
        // the same module as its first generation. `erlc` rejects that filename
        // mismatch, so compile a correctly named temporary copy and preserve
        // the fixture stem on the output. This lets both generations coexist.
        if stderr.contains("does not match file name") {
            return compile_erl_with_mismatched_module(source_path, sources_dir, out_dir);
        }

        return Err(format!(
            "erlc failed for {}:\n{}",
            source_path.display(),
            stderr.trim()
        ));
    }

    let tmp_beam = tmp.path().join(format!("{stem}.beam"));
    let dest_beam = out_dir.join(format!("{stem}.beam"));
    atomic_place_beam(&tmp_beam, &dest_beam)
}

/// Compile a `.erl` file whose `-module(Name)` declaration does not match the
/// file stem. Copies the source to a temp file named `<module_name>.erl`,
/// compiles it there, then places the output as `<original_stem>.beam` in
/// `out_dir` via [`atomic_place_beam`].
///
/// Versioned fixtures use this when two `.beam` files must declare the same
/// module while retaining distinct fixture names on disk.
fn compile_erl_with_mismatched_module(
    source_path: &Path,
    sources_dir: &Path,
    out_dir: &Path,
) -> Result<(), String> {
    // Extract the module name from the source by scanning for `-module(Name).`.
    let source_text = std::fs::read_to_string(source_path).map_err(|e| {
        format!(
            "reading {} for module-name extraction: {e}",
            source_path.display()
        )
    })?;
    let module_name = extract_module_name(&source_text).ok_or_else(|| {
        format!(
            "compile_erl_with_mismatched_module: could not extract module name from {}",
            source_path.display()
        )
    })?;

    // Compute the original stem (used as the output beam filename).
    let original_stem = source_path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("source has no stem: {}", source_path.display()))?;

    // Use a temp directory so the copy does not pollute sources/.
    let tmp = tempfile::tempdir()
        .map_err(|e| format!("creating tempdir for mismatched-module compile: {e}"))?;
    let tmp_src = tmp.path().join(format!("{module_name}.erl"));
    std::fs::copy(source_path, &tmp_src)
        .map_err(|e| format!("copying {source_path:?} -> {tmp_src:?}: {e}"))?;

    // Run from SOURCES_DIR (inside the workspace), not the tempdir: `mise
    // exec` resolves the pinned OTP from the mise config it discovers by
    // walking up from the working directory, and the tempdir (TMPDIR -- e.g.
    // a per-worktree scratch outside the repo) has no mise config above it,
    // so erlc would be unresolvable there. The temp source/output paths are
    // absolute, so the working directory is only mise-config discovery.
    let mut cmd = Command::new("mise");
    cmd.arg("exec")
        .arg("--")
        .arg("erlc")
        .args(ERLC_FIXTURE_OPTS)
        .arg("-o")
        .arg(tmp.path())
        .arg(&tmp_src)
        .current_dir(sources_dir);
    for var in ERLC_SCRUBBED_ENV {
        cmd.env_remove(var);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("spawning erlc (mismatched-module) for {source_path:?}: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "erlc (mismatched-module) failed for {}:\n{}",
            source_path.display(),
            stderr.trim()
        ));
    }

    // `<module_name>.beam` sits in the tempdir; place it as
    // `<original_stem>.beam` in out_dir. atomic_place_beam handles both the
    // cross-filesystem rename hazard (tmp may be on a different filesystem
    // than out_dir, e.g. TMPDIR outside the fixtures tree) and crash-safety
    // (dest_beam is never truncated or deleted before the replacement is
    // fully staged).
    let tmp_beam = tmp.path().join(format!("{module_name}.beam"));
    let dest_beam = out_dir.join(format!("{original_stem}.beam"));
    atomic_place_beam(&tmp_beam, &dest_beam)
}

/// Extract the module name from `-module(Name).` in Erlang source text.
/// Returns `None` if no such declaration is found.
fn extract_module_name(source: &str) -> Option<String> {
    for line in source.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("-module(")
            && let Some(name_end) = rest.find(')')
        {
            let name = rest[..name_end].trim();
            let name = name
                .strip_prefix('\'')
                .and_then(|name| name.strip_suffix('\''))
                .unwrap_or(name);
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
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

/// Check that every `.beam` in each fixture location has a provenance entry,
/// that the recorded source SHA-256 matches the current `.erl` bytes, and that
/// the committed bytes of each escript-recipe fixture match its recorded
/// `[outputs]` SHA-256.
///
/// ## Rationale (backlog: Test discipline -- silent stale fixtures)
///
/// `check-fixture-provenance` iterates from the compiled artefacts inward: for
/// every `.beam` present,
/// a provenance entry must exist and the source hash must be current. This
/// catches the orthogonal failure mode where a `.beam` is added to the
/// fixtures directory without running `gen-fixtures` (and thus without a
/// provenance entry). Escript-recipe fixtures additionally verify their
/// committed output bytes against the `[outputs]` hash, so an edited or
/// partially regenerated recipe `.beam` is caught even though its recipe
/// inputs are unchanged.
///
/// `verify-otp-fixtures` checks `fixtures/otp/*.beam` against the pinned OTP install.
///
/// ## When to run
///
/// Wired into `just gate` so every commit validates the full fixture set.
/// Read-only; does not recompile or write any files.
pub fn cmd_check_fixture_provenance() -> Result<(), String> {
    let workspace_root = workspace_root()?;

    let mut errors: Vec<String> = Vec::new();
    let mut ok_count = 0usize;
    check_fixture_locations(
        &fixture_locations(&workspace_root),
        &workspace_root,
        &mut errors,
        &mut ok_count,
    )?;

    if errors.is_empty() {
        eprintln!("check-fixture-provenance: all {ok_count} fixture(s) match provenance -- ok");
        Ok(())
    } else {
        for e in &errors {
            eprintln!("{e}");
        }
        Err(format!(
            "check-fixture-provenance: {} error(s) detected (see above)",
            errors.len()
        ))
    }
}

/// Check every location, accumulating diagnostics across all of them.
///
/// A location whose pipeline fingerprint cannot be computed (an unreadable
/// sources directory, a missing tool pin) is reported under its label and the
/// remaining locations are still checked, so it cannot discard the drift
/// already collected.
fn check_fixture_locations(
    locations: &[FixtureLocation],
    workspace_root: &Path,
    errors: &mut Vec<String>,
    ok_count: &mut usize,
) -> Result<(), String> {
    for loc in locations {
        match location_pipeline_fingerprint(loc, workspace_root) {
            Ok(current_pipeline) => {
                check_fixture_location(loc, &current_pipeline, errors, ok_count)?;
            }
            Err(error) => errors.push(format!(
                "UNREADABLE [{}]: cannot determine the compile pipeline: {error}",
                loc.label
            )),
        }
    }
    Ok(())
}

/// The diagnostic for a fixture input (source, recipe or committed output)
/// that could not be read, attributed to its fixture so the sweep reports it
/// beside the other drift rather than aborting without the aggregate.
fn unreadable_input(label: &str, stem: &str, error: &str) -> String {
    format!("UNREADABLE [{label}]: cannot hash the inputs of {stem}: {error}")
}

/// Check one fixture location, pushing every detected drift onto `errors` and
/// counting each verified fixture into `ok_count`.
///
/// Returns a fatal error only for IO or manifest failures that prevent the
/// check itself; stale provenance, sources, or output bytes, and fixture
/// inputs that cannot be read, are reported as pushed errors so one broken
/// fixture or location does not hide the others.
fn check_fixture_location(
    loc: &FixtureLocation,
    current_pipeline: &str,
    errors: &mut Vec<String>,
    ok_count: &mut usize,
) -> Result<(), String> {
    let provenance_path = loc.fixtures_dir.join(".provenance.toml");
    let recorded = read_existing_source_hashes(&provenance_path);
    let recorded_outputs = read_existing_hash_table(&provenance_path, "outputs");

    // Walk all .beam files in the fixture dir, skipping the otp/ subdir.
    let beam_files = collect_beam_files(&loc.fixtures_dir);

    // Escript-generated fixtures: stem -> recipe dir. These have no
    // `{stem}.erl`/`{stem}.S`; their provenance hash is the combined hash
    // of the recipe's inputs (see read_escript_fixtures). A malformed
    // manifest is fatal so the declared fixtures cannot silently fall back
    // to MISSING PROVENANCE / MISSING SOURCE.
    let escript_stems: HashMap<String, PathBuf> = match read_escript_fixtures(&loc.fixtures_dir) {
        Ok(pairs) => pairs.into_iter().collect(),
        Err(e) => {
            errors.push(e);
            HashMap::new()
        }
    };

    // The recorded compile-pipeline fingerprint must match the current
    // pipeline. This catches a stale committed `.beam` whose SOURCE is
    // unchanged (so the per-source hash check below passes) but whose bytes
    // no longer match what the current erlc flags would emit -- the exact
    // drift that occurred when `+deterministic` was added without an OTP bump.
    // Only enforced where compiled blobs exist; a missing fingerprint means
    // old-format provenance whose pipeline is unverifiable -> regen required.
    if !beam_files.is_empty() {
        match read_pipeline_fingerprint_from_provenance(&provenance_path) {
            Some(recorded_pipeline) if recorded_pipeline == current_pipeline => {}
            Some(recorded_pipeline) => {
                errors.push(format!(
                    "STALE PIPELINE [{label}]: committed .beam blobs were produced by a \
                     different compile pipeline than the current one\n  \
                     provenance: {recorded_pipeline}\n  current:    {current_pipeline}\n  \
                     (the compiler settings or Elixir pin changed since the fixtures were \
                     generated -- run `cargo xtask gen-fixtures` to regenerate the blobs)",
                    label = loc.label
                ));
            }
            None => {
                errors.push(format!(
                    "MISSING PIPELINE [{label}]: {prov} has no `compile_pipeline` field, so \
                     the committed .beam blobs cannot be verified against the current pipeline \
                     ({current_pipeline})\n  run `cargo xtask gen-fixtures` to regenerate",
                    label = loc.label,
                    prov = provenance_path.display()
                ));
            }
        }
    }

    for beam_path in &beam_files {
        let stem = match beam_path.file_stem().and_then(|s| s.to_str()) {
            Some(s) => s.to_string(),
            None => {
                errors.push(format!(
                    "INTERNAL [{label}]: cannot read stem of {path}",
                    label = loc.label,
                    path = beam_path.display()
                ));
                continue;
            }
        };

        // Every .beam must have a provenance entry.
        let recorded_hash = match recorded.get(&stem) {
            Some(h) => h.clone(),
            None => {
                errors.push(format!(
                    "MISSING PROVENANCE [{label}]: {stem}.beam has no entry in \
                     {prov}\n  run `cargo xtask refresh-fixture-provenance` (no \
                     OTP needed) or `cargo xtask gen-fixtures` to regenerate",
                    label = loc.label,
                    prov = provenance_path.display()
                ));
                continue;
            }
        };

        // Escript-generated fixture: verify against the combined hash of
        // its recipe inputs instead of a single `{stem}.erl`/`{stem}.S`,
        // and verify the committed output bytes against the `[outputs]`
        // hash recorded at the last refresh.
        if let Some(recipe_dir) = escript_stems.get(&stem) {
            let actual = match escript_recipe_hash(recipe_dir) {
                Ok(hash) => hash,
                Err(e) => {
                    errors.push(unreadable_input(loc.label, &stem, &e));
                    continue;
                }
            };
            if actual != recorded_hash {
                errors.push(format!(
                    "STALE [{label}]: {stem} escript-recipe hash mismatch\n  \
                     provenance: {recorded_hash}\n  actual:     {actual}\n  \
                     (a recipe input in {recipe} was edited without re-running the \
                     escript and `cargo xtask refresh-fixture-provenance`)",
                    label = loc.label,
                    recipe = recipe_dir.display()
                ));
                continue;
            }
            match recorded_outputs.get(&stem) {
                Some(recorded_output) => {
                    let actual_output = match sha256_of_file(beam_path) {
                        Ok(hash) => hash,
                        Err(e) => {
                            errors.push(unreadable_input(loc.label, &stem, &e));
                            continue;
                        }
                    };
                    if actual_output == *recorded_output {
                        eprintln!(
                            "check-fixture-provenance [{label}]: ok  {stem} (escript recipe)",
                            label = loc.label
                        );
                        *ok_count += 1;
                    } else {
                        errors.push(format!(
                            "STALE OUTPUT [{label}]: {stem}.beam bytes differ from the \
                             recorded [outputs] hash\n  provenance: {recorded_output}\n  \
                             actual:     {actual_output}\n  \
                             (the committed escript-recipe output changed without \
                             `cargo xtask refresh-fixture-provenance`; regenerate via the \
                             recipe and refresh)",
                            label = loc.label
                        ));
                    }
                }
                None => {
                    errors.push(format!(
                        "MISSING OUTPUT PROVENANCE [{label}]: {stem}.beam has no \
                         [outputs] entry in {prov}\n  \
                         run `cargo xtask refresh-fixture-provenance` to record the \
                         committed recipe output bytes",
                        label = loc.label,
                        prov = provenance_path.display()
                    ));
                }
            }
            continue;
        }

        // Locate the source: prefer .erl, fall back to .S (hand-crafted
        // assembly fixtures that no current OTP compiler emits directly).
        let Some((source_path, source_ext)) = resolve_fixture_source(&loc.sources_dir, &stem)
        else {
            errors.push(format!(
                "MISSING SOURCE [{label}]: {stem}.erl (or {stem}.S / .ex) not found in {} \
                 (provenance entry exists but source is gone)",
                loc.sources_dir.display(),
                label = loc.label
            ));
            continue;
        };

        // The source hash must match the recorded hash.
        let actual = match sha256_of_file(&source_path) {
            Ok(hash) => hash,
            Err(e) => {
                errors.push(unreadable_input(loc.label, &stem, &e));
                continue;
            }
        };
        if actual == recorded_hash {
            eprintln!(
                "check-fixture-provenance [{label}]: ok  {stem}",
                label = loc.label
            );
            *ok_count += 1;
        } else {
            errors.push(format!(
                "STALE [{label}]: {stem}.{source_ext} hash mismatch\n  \
                 provenance: {recorded_hash}\n  actual:     {actual}\n  \
                 (source edited without running `cargo xtask gen-fixtures` \
                 or `cargo xtask refresh-fixture-provenance`)",
                label = loc.label
            ));
        }
    }

    // Also flag provenance entries that have no matching .beam -- orphan
    // records left behind after a fixture was removed.
    for stem in recorded.keys() {
        let beam_path = loc.fixtures_dir.join(format!("{stem}.beam"));
        if !beam_path.exists() {
            errors.push(format!(
                "ORPHAN PROVENANCE [{label}]: entry for {stem} exists in \
                 {prov} but {stem}.beam is absent in {fixtures}\n  \
                 run `cargo xtask refresh-fixture-provenance` to clean up",
                label = loc.label,
                prov = provenance_path.display(),
                fixtures = loc.fixtures_dir.display()
            ));
        }
    }

    Ok(())
}

/// Recompute the SHA-256 of every `.erl` source and update `.provenance.toml`
/// without recompiling any `.beam` files.
///
/// ## When to use instead of `gen-fixtures`
///
/// `gen-fixtures` requires the mise-pinned OTP toolchain (it runs `erlc`).
/// `refresh-fixture-provenance` does not need an OTP installation. Use it when:
///
/// - You added a pre-compiled `.beam` to the fixtures directory alongside its
///   `.erl` source and want to record the provenance without a full regen.
/// - You regenerated an assembly- or escript-backed fixture through its own
///   recipe and need to update the recipe hash.
///
/// It refuses to bless a changed, previously recorded `.erl` source. Only the
/// pinned compiler can prove that the committed `.beam` corresponds to that
/// source; use `gen-fixtures` for those changes.
///
/// ## What it writes
///
/// For each fixture location, reads the current `.erl` files from `sources/`,
/// computes their SHA-256, and rewrites `.provenance.toml [sources]` with the
/// fresh hashes. For escript-recipe fixtures it also re-records the committed
/// `.beam` bytes in `.provenance.toml [outputs]`. The `otp_version` field is
/// preserved from the existing
/// provenance (or set to "unknown" if no provenance exists yet). Only files
/// that have a corresponding `.beam` in the fixtures directory are recorded;
/// source-only files without a compiled artefact are noted but not errors.
pub fn cmd_refresh_fixture_provenance() -> Result<(), String> {
    let workspace_root = workspace_root()?;

    for loc in fixture_locations(&workspace_root) {
        refresh_one_location(&loc, &workspace_root)?;
    }

    eprintln!("refresh-fixture-provenance: all locations updated -- ok");
    Ok(())
}

fn refresh_one_location(loc: &FixtureLocation, workspace_root: &Path) -> Result<(), String> {
    let provenance_path = loc.fixtures_dir.join(".provenance.toml");
    let recorded_hashes = read_existing_source_hashes(&provenance_path);

    // Preserve otp_version from existing provenance if present.
    let otp_version = read_otp_version_from_provenance(&provenance_path)
        .unwrap_or_else(|| read_pinned_otp_version_best_effort(workspace_root));

    // Preserve the recorded compile_pipeline fingerprint if present. refresh does
    // NOT recompile, so it must not claim the blobs were produced by the current
    // pipeline -- it preserves whatever produced them. When no fingerprint is
    // recorded yet (old-format provenance), fall back to the current pipeline as a
    // best-effort seed, mirroring the otp_version handling above.
    let compile_pipeline = match read_pipeline_fingerprint_from_provenance(&provenance_path) {
        Some(recorded) => recorded,
        None => location_pipeline_fingerprint(loc, workspace_root)?,
    };

    // Walk .erl sources and compute hashes.
    let entries = std::fs::read_dir(&loc.sources_dir)
        .map_err(|e| format!("reading sources dir {}: {e}", loc.sources_dir.display()))?;

    let mut source_hashes: Vec<(String, String)> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading sources entry: {e}"))?;
        let path = entry.path();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        // Accept .erl sources and .S hand-crafted assembly sources.
        if ext == "erl" || ext == "S" {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("?")
                .to_string();
            // Only record entries that have a matching .beam in fixtures/.
            let beam_path = loc.fixtures_dir.join(format!("{stem}.beam"));
            if !beam_path.exists() {
                eprintln!(
                    "refresh-fixture-provenance [{label}]: skipping {stem}.{ext} (no matching .beam)",
                    label = loc.label
                );
                continue;
            }
            // Prefer .erl over .S when both exist for the same stem.
            if ext == "S" {
                let erl_path = loc.sources_dir.join(format!("{stem}.erl"));
                if erl_path.exists() {
                    // .erl takes precedence; the .S iteration will be skipped.
                    continue;
                }
            }
            let sha256_hex = sha256_of_file(&path)?;
            ensure_refresh_does_not_bless_changed_source(
                loc.label,
                &stem,
                ext,
                recorded_hashes.get(&stem).map(String::as_str),
                &sha256_hex,
            )?;
            source_hashes.push((stem, sha256_hex));
        } else if ext == "ex" {
            let sha256_hex = sha256_of_file(&path)?;
            for stem in elixir_candidate_stems(&path) {
                let beam_path = loc.fixtures_dir.join(format!("{stem}.beam"));
                if beam_path.exists() && !source_hashes.iter().any(|(s, _)| s == &stem) {
                    ensure_refresh_does_not_bless_changed_source(
                        loc.label,
                        &stem,
                        ext,
                        recorded_hashes.get(&stem).map(String::as_str),
                        &sha256_hex,
                    )?;
                    source_hashes.push((stem, sha256_hex.clone()));
                }
            }
        }
    }

    // Escript-generated fixtures: hash-only, like the .S/.erl entries above and
    // exactly as check-fixture-provenance verifies them. No OTP needed.
    for (stem, recipe_dir) in read_escript_fixtures(&loc.fixtures_dir)? {
        let beam_path = loc.fixtures_dir.join(format!("{stem}.beam"));
        if !beam_path.exists() {
            eprintln!(
                "refresh-fixture-provenance [{label}]: skipping escript fixture {stem} (no matching .beam)",
                label = loc.label
            );
            continue;
        }
        source_hashes.push((stem, escript_recipe_hash(&recipe_dir)?));
    }

    source_hashes.sort_by(|a, b| a.0.cmp(&b.0));

    let git_commit = current_git_commit(workspace_root).unwrap_or_else(|_| "unknown".to_string());
    let generated_at = chrono_free_timestamp();

    let mut sources_section = String::new();
    for (stem, hash) in &source_hashes {
        sources_section.push_str(&hash_table_entry(stem, hash)?);
    }
    let outputs_section = outputs_section(&escript_output_hashes(loc)?)?;

    let provenance = format!(
        "# Generated by: cargo xtask refresh-fixture-provenance\n\
         # Do not hand-edit. Regenerate via `cargo xtask gen-fixtures` (recompiles)\n\
         # or `cargo xtask refresh-fixture-provenance` (hash-only, no OTP needed).\n\
         # compile_pipeline fingerprints the compiler settings (erlc flags,\n\
         # scrubbed env, and the Elixir version when there are .ex sources;\n\
         # preserved here: refresh does not recompile).\n\
         # [sources] records the SHA-256 of each .erl source file and of each\n\
         # .ex adapter file (under every module stem compiled from it) so\n\
         # changed source inputs are detected without re-running the compiler.\n\
         # [outputs] records the SHA-256 of each escript-recipe .beam so committed\n\
         # recipe-output bytes that drifted from the last recorded state are caught.\n\
         \n\
         otp_version      = \"{otp_version}\"\n\
         compile_pipeline = \"{compile_pipeline}\"\n\
         generated_at     = \"{generated_at}\"\n\
         git_commit       = \"{git_commit}\"\n\
         \n\
         [sources]\n\
         {sources_section}\
         {outputs_section}"
    );

    std::fs::write(&provenance_path, &provenance)
        .map_err(|e| format!("writing {}: {e}", provenance_path.display()))?;
    eprintln!(
        "refresh-fixture-provenance [{label}]: wrote {count} entries to {path}",
        label = loc.label,
        count = source_hashes.len(),
        path = provenance_path.display()
    );

    Ok(())
}

fn ensure_refresh_does_not_bless_changed_source(
    location: &str,
    stem: &str,
    extension: &str,
    recorded_hash: Option<&str>,
    current_hash: &str,
) -> Result<(), String> {
    if matches!(extension, "erl" | "ex")
        && let Some(recorded_hash) = recorded_hash
        && recorded_hash != current_hash
    {
        return Err(format!(
            "refresh-fixture-provenance [{location}]: refusing to update changed source \
             {stem}.{extension} without recompiling its .beam; run `cargo xtask gen-fixtures`"
        ));
    }
    Ok(())
}

/// Every fixture stem an Elixir source file could have produced.
fn elixir_candidate_stems(path: &Path) -> Vec<String> {
    let mut candidate_stems = elixir_modules_in_file(path);
    if let Some(file_stem) = path.file_stem().and_then(|s| s.to_str()) {
        candidate_stems.push(file_stem.to_string());
        if !file_stem.starts_with("Elixir.") {
            candidate_stems.push(format!("Elixir.{file_stem}"));
        }
    }
    candidate_stems.sort();
    candidate_stems.dedup();
    candidate_stems
}

/// The top-level modules an Elixir source file defines, each with the `Elixir.`
/// prefix its compiled `.beam` is named by (e.g.
/// `"Elixir.DreamVM.LiveView.Adapter"`). An indented `defmodule` is skipped: in
/// fixture sources that is an example inside documentation.
fn elixir_modules_in_file(path: &Path) -> Vec<String> {
    let mut modules = Vec::new();
    if let Ok(content) = std::fs::read_to_string(path) {
        for line in content.lines() {
            if let Some(rest) = line.trim_end().strip_prefix("defmodule") {
                let rest = rest.trim_start();
                if let Some(mod_name) = rest.split(|c: char| c.is_whitespace() || c == ',').next()
                    && !mod_name.is_empty()
                {
                    let after_trimmed = rest[mod_name.len()..].trim_start();
                    if after_trimmed == "do"
                        || after_trimmed.starts_with("do ")
                        || after_trimmed.starts_with("do\t")
                        || after_trimmed.starts_with("do,")
                        || after_trimmed.starts_with(", do:")
                    {
                        modules.push(format!("Elixir.{mod_name}"));
                    }
                }
            }
        }
    }
    modules
}

/// Resolve an Elixir module fixture stem to its source `.ex` file under `sources_dir`.
///
/// Handles both direct stem matches (e.g. `Mod.ex` for `Elixir.Mod`) and scanning
/// `.ex` files for `defmodule <Mod> do`.
fn resolve_elixir_source(sources_dir: &Path, stem: &str) -> Option<PathBuf> {
    let mod_name = stem.strip_prefix("Elixir.").unwrap_or(stem);

    let direct = sources_dir.join(format!("{mod_name}.ex"));
    if direct.exists() {
        return Some(direct);
    }

    let mut ex_files: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(sources_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("ex") {
                ex_files.push(path);
            }
        }
    }
    ex_files.sort();

    let expected_elixir_stem = format!("Elixir.{mod_name}");
    ex_files
        .into_iter()
        .find(|path| elixir_modules_in_file(path).contains(&expected_elixir_stem))
}

/// Resolve a fixture stem to its source file under `sources_dir`.
///
/// Prefers `{stem}.erl` (the compiled source of record); falls back to
/// `{stem}.S` (hand-crafted BEAM assembly fixtures whose `.beam` is committed
/// pre-built -- no current OTP compiler emits them directly, e.g.
/// `bs_test_tail2_fixture`) and `.ex` (Elixir companion fixtures). Returns the
/// source path and its extension label (`"erl"`, `"S"`, or `"ex"`), or `None` if
/// none exists.
///
/// Every pass resolves sources the same way; keeping the logic in one place
/// prevents them from drifting.
fn resolve_fixture_source(sources_dir: &Path, stem: &str) -> Option<(PathBuf, &'static str)> {
    let erl_path = sources_dir.join(format!("{stem}.erl"));
    if erl_path.exists() {
        return Some((erl_path, "erl"));
    }
    let asm_path = sources_dir.join(format!("{stem}.S"));
    if asm_path.exists() {
        return Some((asm_path, "S"));
    }
    let ex_path = sources_dir.join(format!("{stem}.ex"));
    if ex_path.exists() {
        return Some((ex_path, "ex"));
    }
    if let Some(path) = resolve_elixir_source(sources_dir, stem) {
        return Some((path, "ex"));
    }
    None
}

/// Name of the per-location manifest declaring escript-generated fixtures.
///
/// Lives beside `.provenance.toml` in each `fixtures/` directory. Absent in
/// locations that have no escript-backed fixtures.
const ESCRIPT_FIXTURES_MANIFEST: &str = ".escript-fixtures.toml";

/// Read the escript-generated-fixture manifest for a fixtures directory.
///
/// Returns a list of `(output_stem, recipe_dir)` pairs where `recipe_dir` is
/// the absolute path to the directory holding the `.escript` recipe and its
/// input `.erl` modules. Returns an empty list when the manifest is absent (a
/// location with no escript-backed fixtures).
///
/// Escript-generated fixtures are the second "committed pre-built `.beam`"
/// category alongside `.S` assembly fixtures: `gen-fixtures` never recompiles
/// them (plain `erlc` would erase their special opcodes -- `executable_line`
/// from `cover:compile_beam`, `debug_line` from `+beam_debug_info`), so the
/// `.beam` is committed and drift is caught by hashing the generating inputs
/// via [`escript_recipe_hash`]. See `fixtures/.escript-fixtures.toml`.
///
/// A malformed manifest is a hard error: silently ignoring it would let the
/// declared fixtures fall back to "MISSING PROVENANCE", defeating the check.
fn read_escript_fixtures(fixtures_dir: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let manifest_path = fixtures_dir.join(ESCRIPT_FIXTURES_MANIFEST);
    let text = match std::fs::read_to_string(&manifest_path) {
        Ok(t) => t,
        Err(_) => return Ok(Vec::new()), // no escript fixtures here
    };
    let table: toml::Value =
        toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", manifest_path.display()))?;
    let recipes = match table.get("recipes").and_then(|v| v.as_table()) {
        Some(t) => t,
        None => {
            return Err(format!(
                "{}: missing or malformed [recipes] table",
                manifest_path.display()
            ));
        }
    };

    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for (recipe_dir_name, stems) in recipes {
        let recipe_dir = fixtures_dir.join(recipe_dir_name);
        let stems = stems.as_array().ok_or_else(|| {
            format!(
                "{}: recipes.{recipe_dir_name} must be an array of output stems",
                manifest_path.display()
            )
        })?;
        for stem in stems {
            let stem = stem.as_str().ok_or_else(|| {
                format!(
                    "{}: recipes.{recipe_dir_name} entries must be strings",
                    manifest_path.display()
                )
            })?;
            out.push((stem.to_string(), recipe_dir.clone()));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// Combined SHA-256 over regular inputs in an escript recipe directory.
///
/// Hash each input's name and bytes in sorted filename order. Editing, adding
/// or renaming an input changes the digest. Recipe directories are flat;
/// subdirectories and generated `.beam` files or `erl_crash.dump` are excluded.
fn escript_recipe_hash(recipe_dir: &Path) -> Result<String, String> {
    let entries = std::fs::read_dir(recipe_dir)
        .map_err(|e| format!("reading escript recipe dir {}: {e}", recipe_dir.display()))?;

    let mut files: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading recipe dir entry: {e}"))?;
        let path = entry.path();
        if path.is_file()
            && path.extension().is_none_or(|extension| extension != "beam")
            && path.file_name().is_none_or(|name| name != "erl_crash.dump")
        {
            files.push(path);
        }
    }
    files.sort();

    if files.is_empty() {
        return Err(format!(
            "escript recipe dir {} has no input files to hash",
            recipe_dir.display()
        ));
    }

    let mut hasher = Sha256::new();
    for file in &files {
        let name = file
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("recipe file has no UTF-8 name: {}", file.display()))?;
        let bytes =
            std::fs::read(file).map_err(|e| format!("reading {} for hash: {e}", file.display()))?;
        hasher.update(name.as_bytes());
        hasher.update(b"\0");
        hasher.update(&bytes);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Collect all `.beam` files in `fixtures_dir`, skipping the `otp/` subdirectory.
///
/// `verify-otp-fixtures` checks the freshness of the OTP modules against the
/// pinned OTP install.
fn collect_beam_files(fixtures_dir: &Path) -> Vec<PathBuf> {
    let otp_dir = fixtures_dir.join("otp");
    let mut beams = Vec::new();

    let Ok(entries) = std::fs::read_dir(fixtures_dir) else {
        return beams;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        // Skip the otp/ subdirectory.
        if path == otp_dir {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) == Some("beam") {
            beams.push(path);
        }
    }

    beams.sort();
    beams
}

/// Read the `otp_version` field from an existing `.provenance.toml`.
///
/// Returns `None` if the file does not exist or the field is absent.
fn read_otp_version_from_provenance(provenance_path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(provenance_path).ok()?;
    let table: toml::Value = toml::from_str(&text).ok()?;
    table
        .get("otp_version")
        .and_then(|v| v.as_str())
        .map(String::from)
}

/// Read the `compile_pipeline` fingerprint from an existing `.provenance.toml`.
///
/// Returns `None` if the file does not exist or the field is absent (old-format
/// provenance written before the fingerprint was added). A `None` is treated by
/// callers as "pipeline unknown / changed" so the field gets populated and the
/// gate fails loud until a regen.
fn read_pipeline_fingerprint_from_provenance(provenance_path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(provenance_path).ok()?;
    let table: toml::Value = toml::from_str(&text).ok()?;
    table
        .get("compile_pipeline")
        .and_then(|v| v.as_str())
        .map(String::from)
}

/// Return true if the freshly-computed source hashes differ from what is
/// recorded in provenance: any stem's hash changed, a stem was added, or a
/// stem was removed.
fn source_hashes_changed(
    existing: &HashMap<String, String>,
    computed: &[(String, String)],
) -> bool {
    computed
        .iter()
        .any(|(stem, hash)| existing.get(stem.as_str()).map(String::as_str) != Some(hash.as_str()))
        || existing.len() != computed.len()
}

/// Read the `git_commit` field from an existing `.provenance.toml`.
///
/// Returns `None` if the file does not exist or the field is absent.
/// The `git_commit` field is informational only -- it is written on every
/// provenance rewrite but does NOT trigger rewrites (see idempotency note at
/// the top of this module). This reader is used in tests.
#[cfg_attr(not(test), allow(dead_code))]
fn read_git_commit_from_provenance(provenance_path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(provenance_path).ok()?;
    let table: toml::Value = toml::from_str(&text).ok()?;
    table
        .get("git_commit")
        .and_then(|v| v.as_str())
        .map(String::from)
}

/// Return the pinned OTP version from `mise.toml`, or "unknown" on failure.
///
/// Used by `refresh-fixture-provenance` when no existing provenance is present
/// to seed the field. Best-effort: the provenance is still written even if
/// the version cannot be determined.
fn read_pinned_otp_version_best_effort(workspace_root: &Path) -> String {
    crate::oracle::read_pinned_otp_version(workspace_root).unwrap_or_else(|_| "unknown".to_string())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batched_otp_module_locations_parse_paths_and_missing_modules() {
        let modules = vec!["lists".to_string(), "missing".to_string()];
        let transcript =
            b"lists\0path\0/opt/otp/lib/stdlib/ebin/lists.beam\0missing\0other\0non_existing\0";

        assert_eq!(
            parse_otp_module_locations(&modules, transcript).unwrap(),
            vec![
                OtpModuleLocation::Path("/opt/otp/lib/stdlib/ebin/lists.beam".to_string()),
                OtpModuleLocation::Unavailable("non_existing".to_string()),
            ]
        );
    }

    #[test]
    fn batched_otp_module_locations_reject_misaligned_transcripts() {
        let modules = vec!["lists".to_string()];

        let wrong_module =
            parse_otp_module_locations(&modules, b"maps\0path\0/otp/maps.beam\0").unwrap_err();
        assert!(wrong_module.contains("expected \"lists\""));

        let truncated =
            parse_otp_module_locations(&modules, b"lists\0path\0/otp/lists.beam").unwrap_err();
        assert!(truncated.contains("not NUL-terminated"));
    }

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

    #[test]
    fn generated_source_hashes_roundtrip_literal_dotted_module_name() {
        let directory = tempfile::tempdir().expect("create provenance test directory");
        let path = directory.path().join("provenance.toml");
        let ordinary = hash_table_entry("ordinary_module", "ordinary_hash")
            .expect("serialize bare source key");
        assert_eq!(ordinary, "ordinary_module = \"ordinary_hash\"\n");
        let dotted = hash_table_entry("Elixir.PortedNif.Native", "native_hash")
            .expect("serialize literal dotted source key");
        std::fs::write(&path, format!("[sources]\n{ordinary}{dotted}"))
            .expect("write generated source hashes");
        assert_eq!(
            read_existing_source_hashes(&path),
            HashMap::from([
                ("ordinary_module".to_owned(), "ordinary_hash".to_owned()),
                (
                    "Elixir.PortedNif.Native".to_owned(),
                    "native_hash".to_owned()
                ),
            ]),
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

    // -----------------------------------------------------------------------
    // check-fixture-provenance tests
    // -----------------------------------------------------------------------

    /// `collect_beam_files` must skip the `otp/` subdirectory.
    ///
    /// OTP behaviour-module copies are checked by `verify-otp-fixtures`, not
    /// by provenance-hash matching. Including them here would produce false
    /// "MISSING PROVENANCE" errors for every standard OTP module.
    #[test]
    fn collect_beam_files_skips_otp_subdir() {
        let dir = tempfile::tempdir().expect("creating tempdir must succeed");
        let fixtures = dir.path();

        // Create a top-level .beam and one inside otp/.
        let otp_dir = fixtures.join("otp");
        std::fs::create_dir(&otp_dir).expect("creating otp dir must succeed");
        std::fs::write(fixtures.join("arith.beam"), b"fake beam").expect("write must succeed");
        std::fs::write(otp_dir.join("gen_server.beam"), b"fake otp beam")
            .expect("write must succeed");

        let beams = collect_beam_files(fixtures);
        assert_eq!(
            beams.len(),
            1,
            "must find exactly one beam (not the otp/ one)"
        );
        assert_eq!(
            beams[0].file_name().unwrap(),
            "arith.beam",
            "must find arith.beam"
        );
    }

    /// `collect_beam_files` returns an empty vec for an empty directory.
    #[test]
    fn collect_beam_files_empty_dir_returns_empty() {
        let dir = tempfile::tempdir().expect("creating tempdir must succeed");
        let beams = collect_beam_files(dir.path());
        assert!(beams.is_empty(), "empty fixture dir must yield empty vec");
    }

    /// `collect_beam_files` ignores non-.beam files in the fixture directory.
    #[test]
    fn collect_beam_files_ignores_non_beam_files() {
        let dir = tempfile::tempdir().expect("creating tempdir must succeed");
        let fixtures = dir.path();
        std::fs::write(fixtures.join("arith.beam"), b"beam").expect("write must succeed");
        std::fs::write(fixtures.join(".provenance.toml"), b"toml").expect("write must succeed");
        std::fs::write(fixtures.join("arith.erl"), b"erl").expect("write must succeed");

        let beams = collect_beam_files(fixtures);
        assert_eq!(beams.len(), 1, "must find only the .beam file");
    }

    /// `collect_beam_files` returns files in sorted order (deterministic output).
    #[test]
    fn collect_beam_files_is_sorted() {
        let dir = tempfile::tempdir().expect("creating tempdir must succeed");
        let fixtures = dir.path();
        std::fs::write(fixtures.join("ring.beam"), b"b").expect("write must succeed");
        std::fs::write(fixtures.join("arith.beam"), b"a").expect("write must succeed");
        std::fs::write(fixtures.join("factorial.beam"), b"c").expect("write must succeed");

        let beams = collect_beam_files(fixtures);
        let names: Vec<&str> = beams
            .iter()
            .map(|p| p.file_name().unwrap().to_str().unwrap())
            .collect();
        assert_eq!(
            names,
            ["arith.beam", "factorial.beam", "ring.beam"],
            "collect_beam_files must return sorted results"
        );
    }

    /// `read_otp_version_from_provenance` extracts the version from a valid file.
    #[test]
    fn read_otp_version_from_provenance_parses_version() {
        let path = std::path::Path::new("/tmp/dreamvm_test_otp_ver.toml");
        std::fs::write(
            path,
            "otp_version = \"29.0.5\"\ngenerated_at = \"2026-01-01T00:00:00Z\"\n",
        )
        .expect("write must succeed");

        let ver = read_otp_version_from_provenance(path);
        let _ = std::fs::remove_file(path);

        assert_eq!(
            ver.as_deref(),
            Some("29.0.5"),
            "must extract otp_version from provenance"
        );
    }

    /// `read_otp_version_from_provenance` returns None for a missing file.
    #[test]
    fn read_otp_version_from_provenance_missing_returns_none() {
        let path = std::path::Path::new("/tmp/dreamvm_test_no_otp_ver_xyzzy.toml");
        let _ = std::fs::remove_file(path);
        let ver = read_otp_version_from_provenance(path);
        assert!(
            ver.is_none(),
            "missing provenance file must return None for otp_version"
        );
    }

    /// `read_git_commit_from_provenance` extracts the commit from a valid file.
    #[test]
    fn read_git_commit_from_provenance_parses_commit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("prov.toml");
        std::fs::write(
            &path,
            "otp_version = \"29.0.5\"\ngit_commit = \"deadbeefcafe\"\n",
        )
        .expect("write must succeed");
        assert_eq!(
            read_git_commit_from_provenance(&path).as_deref(),
            Some("deadbeefcafe"),
            "must extract git_commit from provenance"
        );
    }

    /// `read_git_commit_from_provenance` returns None when the field is absent.
    #[test]
    fn read_git_commit_from_provenance_absent_returns_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("prov.toml");
        std::fs::write(&path, "otp_version = \"29.0.5\"\n").expect("write must succeed");
        assert!(read_git_commit_from_provenance(&path).is_none());
    }

    // -----------------------------------------------------------------------
    // source_hashes_changed -- provenance drift trigger
    // -----------------------------------------------------------------------

    /// Identical recorded and computed hashes -> no change.
    #[test]
    fn source_hashes_changed_identical_is_false() {
        let existing: HashMap<String, String> = [
            ("a".to_string(), "h1".to_string()),
            ("b".to_string(), "h2".to_string()),
        ]
        .into_iter()
        .collect();
        let computed = vec![
            ("a".to_string(), "h1".to_string()),
            ("b".to_string(), "h2".to_string()),
        ];
        assert!(!source_hashes_changed(&existing, &computed));
    }

    /// A changed hash for an existing stem -> change detected.
    #[test]
    fn source_hashes_changed_modified_hash_is_true() {
        let existing: HashMap<String, String> =
            [("a".to_string(), "h1".to_string())].into_iter().collect();
        let computed = vec![("a".to_string(), "DIFFERENT".to_string())];
        assert!(source_hashes_changed(&existing, &computed));
    }

    /// A newly added source (e.g. a freshly-included `.S` fixture) -> change.
    /// This is the BC/R2 F-0005 case: the `.S`-backed entry that the old
    /// `.erl`-only path dropped now appears, which must trigger a rewrite.
    #[test]
    fn source_hashes_changed_added_stem_is_true() {
        let existing: HashMap<String, String> = [("erl_one".to_string(), "h1".to_string())]
            .into_iter()
            .collect();
        // Computed set now also includes a `.S`-backed stem.
        let computed = vec![
            ("erl_one".to_string(), "h1".to_string()),
            ("bs_test_tail2_fixture".to_string(), "asmhash".to_string()),
        ];
        assert!(
            source_hashes_changed(&existing, &computed),
            "a newly included source stem must trigger a provenance rewrite"
        );
    }

    /// A removed stem (count shrank) -> change.
    #[test]
    fn source_hashes_changed_removed_stem_is_true() {
        let existing: HashMap<String, String> = [
            ("a".to_string(), "h1".to_string()),
            ("b".to_string(), "h2".to_string()),
        ]
        .into_iter()
        .collect();
        let computed = vec![("a".to_string(), "h1".to_string())];
        assert!(source_hashes_changed(&existing, &computed));
    }

    // -----------------------------------------------------------------------
    // resolve_fixture_source -- .erl/.S source resolution
    // -----------------------------------------------------------------------

    /// A stem backed only by a `.S` file resolves to that `.S` source.
    ///
    /// Regression guard: source resolution once hardcoded `{stem}.erl`
    /// and reported every `.S`-backed fixture (e.g. `bs_test_tail2_fixture`)
    /// as MISSING, failing the whole pass even though the provenance hash was
    /// current. The `.S` fallback fixes that.
    #[test]
    fn resolve_fixture_source_falls_back_to_asm() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sources = dir.path();
        std::fs::write(sources.join("bs_test_tail2_fixture.S"), b"{module, x}.\n")
            .expect("write .S must succeed");

        let resolved = resolve_fixture_source(sources, "bs_test_tail2_fixture");
        let (path, ext) = resolved.expect("a .S-only stem must resolve to its .S source");
        assert_eq!(ext, "S", "must report the .S extension");
        assert_eq!(
            path.file_name().unwrap(),
            "bs_test_tail2_fixture.S",
            "must resolve to the .S file"
        );
    }

    /// `.erl` wins when both `.erl` and `.S` exist for the same stem (the
    /// `.erl` is the compiled source of record).
    #[test]
    fn resolve_fixture_source_prefers_erl_over_asm() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sources = dir.path();
        std::fs::write(sources.join("dual.erl"), b"-module(dual).\n").expect("write .erl");
        std::fs::write(sources.join("dual.S"), b"{module, dual}.\n").expect("write .S");

        let (path, ext) = resolve_fixture_source(sources, "dual").expect("must resolve");
        assert_eq!(ext, "erl", ".erl must take precedence over .S");
        assert_eq!(path.file_name().unwrap(), "dual.erl");
    }

    /// A stem with neither source resolves to `None`.
    #[test]
    fn resolve_fixture_source_missing_returns_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(
            resolve_fixture_source(dir.path(), "ghost").is_none(),
            "a stem with no source must resolve to None"
        );
    }

    /// An Elixir module stem resolves to its .ex source declaring `defmodule <Mod> do`.
    #[test]
    fn resolve_fixture_source_resolves_elixir_module_via_defmodule() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sources = dir.path();
        std::fs::write(
            sources.join("liveview_adapter.ex"),
            b"defmodule DreamVM.LiveView.Adapter do\n  def mount, do: :ok\nend\n",
        )
        .expect("write .ex");

        let (path, ext) = resolve_fixture_source(sources, "Elixir.DreamVM.LiveView.Adapter")
            .expect("must resolve via defmodule scan");
        assert_eq!(ext, "ex");
        assert_eq!(path.file_name().unwrap(), "liveview_adapter.ex");
    }

    /// An Elixir module stem resolves via direct stem match without the `Elixir.` prefix.
    #[test]
    fn resolve_fixture_source_resolves_elixir_module_direct_stem() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sources = dir.path();
        std::fs::write(
            sources.join("DreamVM.Test.Clock.ex"),
            b"defmodule DreamVM.Test.Clock do\nend\n",
        )
        .expect("write .ex");

        let (path, ext) = resolve_fixture_source(sources, "Elixir.DreamVM.Test.Clock")
            .expect("must resolve via direct stem without Elixir prefix");
        assert_eq!(ext, "ex");
        assert_eq!(path.file_name().unwrap(), "DreamVM.Test.Clock.ex");
    }

    /// `check-fixture-provenance` succeeds when .beam, .erl source, and
    /// provenance are all consistent.
    ///
    /// This test exercises the happy path using an in-memory fixture tree
    /// so no real OTP toolchain is required.
    #[test]
    fn check_fixture_provenance_passes_when_consistent() {
        let dir = tempfile::tempdir().expect("creating tempdir must succeed");
        let root = dir.path();

        let sources = root.join("sources");
        let fixtures_dir = root.join("fixtures");
        std::fs::create_dir(&sources).expect("creating sources dir must succeed");
        std::fs::create_dir(&fixtures_dir).expect("creating fixtures dir must succeed");

        // Write a source and a matching .beam stub.
        let erl_content = b"-module(hello). -export([go/0]). go() -> ok.\n";
        std::fs::write(sources.join("hello.erl"), erl_content).expect("write source must succeed");
        std::fs::write(fixtures_dir.join("hello.beam"), b"fake beam bytes")
            .expect("write beam must succeed");

        // Write a provenance file with the correct hash.
        let hash = sha256_of_bytes(erl_content);
        let prov = format!(
            "otp_version = \"29.0.5\"\ngenerated_at = \"2026-01-01T00:00:00Z\"\n\
             git_commit = \"abc\"\n\n[sources]\nhello = \"{hash}\"\n"
        );
        std::fs::write(fixtures_dir.join(".provenance.toml"), prov)
            .expect("write provenance must succeed");

        // Run the check against our synthetic fixture location.
        let loc = FixtureLocation {
            label: "test",
            sources_dir: sources,
            fixtures_dir: fixtures_dir.clone(),
        };
        let provenance_path = fixtures_dir.join(".provenance.toml");
        let recorded = read_existing_source_hashes(&provenance_path);
        let beams = collect_beam_files(&fixtures_dir);

        assert_eq!(beams.len(), 1, "must find exactly one beam");
        let stem = beams[0]
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap()
            .to_string();
        assert_eq!(stem, "hello");
        let recorded_hash = recorded.get(&stem).expect("must have provenance entry");
        let erl_path = loc.sources_dir.join("hello.erl");
        let actual = sha256_of_file(&erl_path).expect("sha256 must succeed");
        assert_eq!(&actual, recorded_hash, "hash must match provenance");
    }

    /// `check-fixture-provenance` rejects a .beam with no provenance entry.
    #[test]
    fn check_fixture_provenance_rejects_beam_without_provenance_entry() {
        let dir = tempfile::tempdir().expect("creating tempdir must succeed");
        let root = dir.path();

        let sources = root.join("sources");
        let fixtures_dir = root.join("fixtures");
        std::fs::create_dir(&sources).expect("creating sources dir must succeed");
        std::fs::create_dir(&fixtures_dir).expect("creating fixtures dir must succeed");

        std::fs::write(sources.join("mystery.erl"), b"-module(mystery).\n")
            .expect("write source must succeed");
        std::fs::write(fixtures_dir.join("mystery.beam"), b"bytes")
            .expect("write beam must succeed");
        // Provenance has no entry for "mystery".
        std::fs::write(
            fixtures_dir.join(".provenance.toml"),
            "otp_version = \"29.0.5\"\n\n[sources]\n",
        )
        .expect("write provenance must succeed");

        let provenance_path = fixtures_dir.join(".provenance.toml");
        let recorded = read_existing_source_hashes(&provenance_path);
        let beams = collect_beam_files(&fixtures_dir);

        assert_eq!(beams.len(), 1);
        let stem = beams[0]
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap()
            .to_string();
        // This is the condition check-fixture-provenance catches.
        assert!(
            !recorded.contains_key(&stem),
            "missing provenance entry must be detected"
        );
    }

    /// The provenance checker rejects an escript-recipe fixture whose
    /// committed `.beam` bytes changed on disk while `.provenance.toml`
    /// still records the prior `[outputs]` hash. Unmodified bytes pass.
    #[test]
    fn check_fixture_provenance_rejects_stale_escript_output_bytes() {
        let dir = tempfile::tempdir().expect("creating tempdir must succeed");
        let root = dir.path();

        let sources = root.join("sources");
        let fixtures_dir = root.join("fixtures");
        let recipe = fixtures_dir.join("cover_gen");
        std::fs::create_dir(&sources).expect("creating sources dir must succeed");
        std::fs::create_dir(&fixtures_dir).expect("creating fixtures dir must succeed");
        std::fs::create_dir(&recipe).expect("creating recipe dir must succeed");
        std::fs::write(recipe.join("gen.escript"), b"main(_) -> ok.\n")
            .expect("write escript must succeed");
        std::fs::write(recipe.join("cover_target.erl"), b"-module(cover_target).\n")
            .expect("write recipe source must succeed");
        std::fs::write(
            fixtures_dir.join(ESCRIPT_FIXTURES_MANIFEST),
            "[recipes]\ncover_gen = [\"out_a\"]\n",
        )
        .expect("write manifest must succeed");

        let beam_path = fixtures_dir.join("out_a.beam");
        std::fs::write(&beam_path, b"original committed bytes").expect("write beam must succeed");

        // Provenance records the recipe-input hash in [sources] and the
        // hash of the bytes currently on disk in [outputs], exactly as
        // refresh-fixture-provenance writes them.
        let recipe_hash = escript_recipe_hash(&recipe).expect("hash recipe inputs");
        let output_hash = sha256_of_file(&beam_path).expect("hash committed output");
        let prov = format!(
            "otp_version = \"29.1.2\"\n\
             compile_pipeline = \"{}\"\n\
             generated_at = \"2026-01-01T00:00:00Z\"\n\
             git_commit = \"abc\"\n\n\
             [sources]\n\
             out_a = \"{recipe_hash}\"\n\n\
             [outputs]\n\
             out_a = \"{output_hash}\"\n",
            compile_pipeline_fingerprint()
        );
        std::fs::write(fixtures_dir.join(".provenance.toml"), prov)
            .expect("write provenance must succeed");

        let loc = FixtureLocation {
            label: "test",
            sources_dir: sources,
            fixtures_dir: fixtures_dir.clone(),
        };

        // Control: unmodified committed bytes match the recorded output.
        let mut errors = Vec::new();
        let mut ok_count = 0usize;
        check_fixture_location(
            &loc,
            &compile_pipeline_fingerprint(),
            &mut errors,
            &mut ok_count,
        )
        .expect("checking the location must not fail fatally");
        assert!(
            errors.is_empty(),
            "unmodified recipe output must verify clean: {errors:?}"
        );
        assert_eq!(ok_count, 1, "the escript fixture counts as verified");

        // Drift: the committed bytes change while provenance keeps the
        // prior [outputs] hash. The checker must reject the fixture.
        std::fs::write(&beam_path, b"edited committed bytes").expect("rewrite beam must succeed");
        let mut errors = Vec::new();
        let mut ok_count = 0usize;
        check_fixture_location(
            &loc,
            &compile_pipeline_fingerprint(),
            &mut errors,
            &mut ok_count,
        )
        .expect("checking the location must not fail fatally");
        assert_eq!(
            errors.len(),
            1,
            "stale output bytes must produce exactly one error: {errors:?}"
        );
        assert!(
            errors[0].contains("STALE OUTPUT") && errors[0].contains("out_a.beam"),
            "the error must name the drifted output: {:?}",
            errors[0]
        );
        assert_eq!(ok_count, 0, "a stale output must not count as verified");
    }

    /// A fixture whose source cannot be read is reported as an attributable
    /// error beside the other drift; it must not abort the sweep and drop the
    /// diagnostics already collected for earlier fixtures.
    #[test]
    fn check_fixture_provenance_collects_unreadable_source_with_other_drift() {
        let dir = tempfile::tempdir().expect("creating tempdir must succeed");
        let root = dir.path();
        let sources = root.join("sources");
        let fixtures_dir = root.join("fixtures");
        std::fs::create_dir(&sources).expect("creating sources dir must succeed");
        std::fs::create_dir(&fixtures_dir).expect("creating fixtures dir must succeed");

        // `a` is stale (source edited after provenance). `b`'s "source" is a
        // directory, which exists but cannot be read as a file. `c` is stale
        // too and sorts after `b`, so it is lost if `b` aborts the sweep.
        for stem in ["a", "b", "c"] {
            std::fs::write(fixtures_dir.join(format!("{stem}.beam")), b"beam")
                .expect("write beam must succeed");
        }
        std::fs::write(sources.join("a.erl"), b"-module(a). % edited\n").expect("write a.erl");
        std::fs::create_dir(sources.join("b.erl")).expect("make b.erl unreadable as a file");
        std::fs::write(sources.join("c.erl"), b"-module(c). % edited\n").expect("write c.erl");
        let stale = sha256_of_bytes(b"-module(old).\n");
        let prov = format!(
            "otp_version = \"29.1.2\"\n\
             compile_pipeline = \"{}\"\n\
             generated_at = \"2026-01-01T00:00:00Z\"\n\
             git_commit = \"abc\"\n\n\
             [sources]\n\
             a = \"{stale}\"\n\
             b = \"{stale}\"\n\
             c = \"{stale}\"\n",
            compile_pipeline_fingerprint()
        );
        std::fs::write(fixtures_dir.join(".provenance.toml"), prov)
            .expect("write provenance must succeed");

        let loc = FixtureLocation {
            label: "test",
            sources_dir: sources,
            fixtures_dir,
        };
        let mut errors = Vec::new();
        let mut ok_count = 0usize;
        check_fixture_location(
            &loc,
            &compile_pipeline_fingerprint(),
            &mut errors,
            &mut ok_count,
        )
        .expect("an unreadable fixture input is a collected error, not a fatal one");

        assert_eq!(errors.len(), 3, "{errors:?}");
        assert!(errors[0].starts_with("STALE [test]: a.erl"), "{errors:?}");
        assert!(
            errors[1].starts_with("UNREADABLE [test]:") && errors[1].contains(" b:"),
            "{errors:?}"
        );
        assert!(errors[2].starts_with("STALE [test]: c.erl"), "{errors:?}");
        assert_eq!(ok_count, 0);
    }

    /// A location whose pipeline fingerprint cannot be computed is reported
    /// under its label; it must not discard the drift found at the locations
    /// checked before it, nor stop the ones after it from being checked.
    #[test]
    fn check_fixture_locations_collects_an_unreadable_location_with_other_drift() {
        let dir = tempfile::tempdir().expect("creating tempdir must succeed");
        let root = dir.path();
        let sources = root.join("sources");
        let fixtures_dir = root.join("fixtures");
        std::fs::create_dir(&sources).expect("creating sources dir must succeed");
        std::fs::create_dir(&fixtures_dir).expect("creating fixtures dir must succeed");
        std::fs::write(fixtures_dir.join("a.beam"), b"beam").expect("write beam");
        std::fs::write(sources.join("a.erl"), b"-module(a). % edited\n").expect("write a.erl");
        let prov = format!(
            "otp_version = \"29.1.2\"\n\
             compile_pipeline = \"{}\"\n\
             generated_at = \"2026-01-01T00:00:00Z\"\n\
             git_commit = \"abc\"\n\n\
             [sources]\n\
             a = \"{}\"\n",
            compile_pipeline_fingerprint(),
            sha256_of_bytes(b"-module(old).\n")
        );
        std::fs::write(fixtures_dir.join(".provenance.toml"), prov).expect("write provenance");

        let locations = [
            FixtureLocation {
                label: "stale",
                sources_dir: sources.clone(),
                fixtures_dir: fixtures_dir.clone(),
            },
            FixtureLocation {
                label: "unreadable",
                sources_dir: root.join("missing-sources"),
                fixtures_dir: root.join("missing-fixtures"),
            },
            FixtureLocation {
                label: "stale-again",
                sources_dir: sources,
                fixtures_dir,
            },
        ];
        let mut errors = Vec::new();
        let mut ok_count = 0usize;
        check_fixture_locations(&locations, root, &mut errors, &mut ok_count)
            .expect("an unreadable location is a collected error, not a fatal one");

        assert_eq!(errors.len(), 3, "{errors:?}");
        assert!(errors[0].starts_with("STALE [stale]: a.erl"), "{errors:?}");
        assert!(
            errors[1].starts_with("UNREADABLE [unreadable]:")
                && errors[1].contains("missing-sources"),
            "{errors:?}"
        );
        assert!(
            errors[2].starts_with("STALE [stale-again]: a.erl"),
            "the location after the unreadable one is still checked: {errors:?}"
        );
        assert_eq!(ok_count, 0);
    }

    // -----------------------------------------------------------------------
    // compile_pipeline_fingerprint -- stale-blob (changed pipeline) detection
    // -----------------------------------------------------------------------

    /// The fingerprint is stable and names the flags + scrubbed env it covers.
    /// If this string ever changes, every `.provenance.toml` must be regenerated
    /// (the whole point of the check), so the constant is asserted explicitly.
    #[test]
    fn compile_pipeline_fingerprint_is_stable_and_descriptive() {
        let fp = compile_pipeline_fingerprint();
        assert_eq!(
            fp, "erlc-opts=[+deterministic];scrub-env=[ERL_AFLAGS,ERL_FLAGS,ERLC_EMULATOR]",
            "the recorded compile-pipeline fingerprint changed -- if this is intentional, \
             regenerate every .provenance.toml via `cargo xtask gen-fixtures`"
        );
        // Two calls must agree (no nondeterminism).
        assert_eq!(fp, compile_pipeline_fingerprint());
    }

    /// Adding a hypothetical erlc flag must change the fingerprint, which is what
    /// makes `check-fixture-provenance` fail loud on a pipeline change. Modelled
    /// on the real `+deterministic` drift.
    #[test]
    fn compile_pipeline_fingerprint_changes_when_flags_change() {
        // Mirror the fingerprint construction with an extra flag.
        let with_extra = format!(
            "erlc-opts=[{}];scrub-env=[{}]",
            ["+deterministic", "+debug_info"].join(","),
            ERLC_SCRUBBED_ENV.join(","),
        );
        assert_ne!(
            compile_pipeline_fingerprint(),
            with_extra,
            "adding a compile flag must change the fingerprint so the stale blob is caught"
        );
    }

    /// An Elixir bump invalidates locations with `.ex` sources and no others.
    #[test]
    fn elixir_pin_is_part_of_the_pipeline_only_for_elixir_sources() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let loc = FixtureLocation {
            label: "test",
            sources_dir: root.to_path_buf(),
            fixtures_dir: root.join("fixtures"),
        };
        let pin = |version: &str| {
            let text = format!("[tools]\nelixir = \"{version}\"\n");
            std::fs::write(root.join("mise.toml"), text).expect("write mise.toml");
            location_pipeline_fingerprint(&loc, root).expect("fingerprint")
        };
        assert_eq!(pin("1.20.4-otp-29"), compile_pipeline_fingerprint());

        std::fs::write(root.join("sample.ex"), "defmodule Sample do\nend\n").expect("write .ex");
        let old = pin("1.20.4-otp-29");
        assert!(old.contains("elixir=1.20.4-otp-29"), "{old}");
        assert_ne!(old, pin("1.20.5-otp-29"));
    }

    /// `read_pipeline_fingerprint_from_provenance` extracts the field when present.
    #[test]
    fn read_pipeline_fingerprint_parses_field() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("prov.toml");
        std::fs::write(
            &path,
            "otp_version = \"29.0.5\"\ncompile_pipeline = \"erlc-opts=[+deterministic];scrub-env=[]\"\n",
        )
        .expect("write must succeed");
        assert_eq!(
            read_pipeline_fingerprint_from_provenance(&path).as_deref(),
            Some("erlc-opts=[+deterministic];scrub-env=[]"),
            "must extract compile_pipeline from provenance"
        );
    }

    /// `read_pipeline_fingerprint_from_provenance` returns None for old-format
    /// provenance that predates the field (callers treat None as "changed").
    #[test]
    fn read_pipeline_fingerprint_absent_returns_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("prov.toml");
        std::fs::write(&path, "otp_version = \"29.0.5\"\n").expect("write must succeed");
        assert!(
            read_pipeline_fingerprint_from_provenance(&path).is_none(),
            "provenance without compile_pipeline must read as None"
        );
    }

    /// `check-fixture-provenance` rejects a .beam whose source hash has changed.
    #[test]
    fn check_fixture_provenance_rejects_stale_source_hash() {
        let dir = tempfile::tempdir().expect("creating tempdir must succeed");
        let root = dir.path();

        let sources = root.join("sources");
        let fixtures_dir = root.join("fixtures");
        std::fs::create_dir(&sources).expect("creating sources dir must succeed");
        std::fs::create_dir(&fixtures_dir).expect("creating fixtures dir must succeed");

        let original_content = b"-module(arith). -export([add/2]). add(A,B) -> A+B.\n";
        std::fs::write(sources.join("arith.erl"), original_content)
            .expect("write source must succeed");
        std::fs::write(fixtures_dir.join("arith.beam"), b"fake beam")
            .expect("write beam must succeed");

        // Provenance records the hash of the ORIGINAL content.
        let original_hash = sha256_of_bytes(original_content);
        let prov = format!("otp_version = \"29.0.5\"\n\n[sources]\narith = \"{original_hash}\"\n");
        std::fs::write(fixtures_dir.join(".provenance.toml"), prov)
            .expect("write provenance must succeed");

        // Now silently modify the source (simulating "edited without regen").
        let modified_content =
            b"-module(arith). -export([add/2,sub/2]). add(A,B) -> A+B. sub(A,B) -> A-B.\n";
        std::fs::write(sources.join("arith.erl"), modified_content)
            .expect("overwrite source must succeed");

        let provenance_path = fixtures_dir.join(".provenance.toml");
        let recorded = read_existing_source_hashes(&provenance_path);
        let erl_path = sources.join("arith.erl");
        let actual_hash = sha256_of_file(&erl_path).expect("sha256 must succeed");
        let recorded_hash = recorded.get("arith").expect("provenance entry must exist");

        // The actual hash of the modified file must differ from the recorded hash.
        assert_ne!(
            &actual_hash, recorded_hash,
            "modified source must produce a different hash than recorded provenance"
        );
    }

    // -----------------------------------------------------------------------
    // escript-generated fixtures -- recipe hashing + manifest parsing
    // -----------------------------------------------------------------------

    /// The recipe hash is deterministic and flips when ANY input changes --
    /// the drift guard for an escript-produced `.beam` (edit the `.escript` or
    /// a base `.erl` and `check-fixture-provenance` reports STALE).
    #[test]
    fn escript_recipe_hash_is_deterministic_and_input_sensitive() {
        let dir = tempfile::tempdir().expect("tempdir");
        let recipe = dir.path().join("cover_gen");
        std::fs::create_dir(&recipe).expect("mkdir recipe");
        std::fs::write(recipe.join("gen.escript"), b"main(_) -> ok.\n").expect("write escript");
        std::fs::write(recipe.join("cover_target.erl"), b"-module(cover_target).\n")
            .expect("write erl");

        let h1 = escript_recipe_hash(&recipe).expect("hash 1");
        let h2 = escript_recipe_hash(&recipe).expect("hash 2");
        assert_eq!(h1, h2, "same inputs must hash identically");

        std::fs::write(recipe.join("cover_target.beam"), b"generated BEAM")
            .expect("write generated output");
        std::fs::write(recipe.join("erl_crash.dump"), b"generator crash")
            .expect("write crash output");
        assert_eq!(
            escript_recipe_hash(&recipe).expect("hash with outputs"),
            h2,
            "generated outputs must not change input provenance"
        );

        std::fs::write(
            recipe.join("cover_target.beam"),
            b"replacement generated BEAM",
        )
        .expect("rewrite generated output");
        assert_eq!(
            escript_recipe_hash(&recipe).expect("hash rewritten output"),
            h2
        );

        // Edit one input -> hash must change (drift detected).
        std::fs::write(
            recipe.join("cover_target.erl"),
            b"-module(cover_target). %% edit\n",
        )
        .expect("re-write erl");
        let h3 = escript_recipe_hash(&recipe).expect("hash 3");
        assert_ne!(
            h1, h3,
            "editing a recipe input must change the combined hash"
        );

        // Adding a new input file must also change the hash.
        std::fs::write(recipe.join("extra.erl"), b"-module(extra).\n").expect("write extra");
        let h4 = escript_recipe_hash(&recipe).expect("hash 4");
        assert_ne!(
            h3, h4,
            "adding a recipe input must change the combined hash"
        );
        std::fs::rename(recipe.join("extra.erl"), recipe.join("renamed.erl"))
            .expect("rename input");
        assert_ne!(
            escript_recipe_hash(&recipe).expect("hash renamed input"),
            h4
        );
    }

    /// An empty recipe directory is an error (nothing to anchor provenance to).
    #[test]
    fn escript_recipe_hash_empty_dir_is_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let recipe = dir.path().join("empty_gen");
        std::fs::create_dir(&recipe).expect("mkdir");
        assert!(
            escript_recipe_hash(&recipe).is_err(),
            "an empty recipe dir must be an error, not a silent all-zero hash"
        );
        std::fs::write(recipe.join("output.beam"), b"generated").expect("write output");
        std::fs::write(recipe.join("erl_crash.dump"), b"crash").expect("write crash dump");
        assert!(
            escript_recipe_hash(&recipe).is_err(),
            "outputs are not recipe inputs"
        );
    }

    /// A fixtures dir with no manifest yields no escript fixtures (the common
    /// case for locations like dreamvm / dreamvm-host-runtime).
    #[test]
    fn read_escript_fixtures_absent_returns_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pairs = read_escript_fixtures(dir.path()).expect("absent manifest is ok");
        assert!(pairs.is_empty(), "no manifest -> no escript fixtures");
    }

    /// A well-formed manifest maps each output stem to its recipe directory.
    #[test]
    fn read_escript_fixtures_parses_recipes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fixtures = dir.path();
        std::fs::write(
            fixtures.join(ESCRIPT_FIXTURES_MANIFEST),
            "[recipes]\ncover_gen = [\"cover_compiled\", \"debug_line_compiled\"]\n",
        )
        .expect("write manifest");

        let pairs = read_escript_fixtures(fixtures).expect("parse");
        // Sorted by stem.
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0].0, "cover_compiled");
        assert_eq!(pairs[0].1, fixtures.join("cover_gen"));
        assert_eq!(pairs[1].0, "debug_line_compiled");
        assert_eq!(pairs[1].1, fixtures.join("cover_gen"));
    }

    /// A malformed manifest is a hard error -- silently ignoring it would let
    /// the declared fixtures fall back to MISSING PROVENANCE.
    #[test]
    fn read_escript_fixtures_malformed_is_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fixtures = dir.path();
        std::fs::write(
            fixtures.join(ESCRIPT_FIXTURES_MANIFEST),
            "this is not ][[ toml",
        )
        .expect("write");
        assert!(
            read_escript_fixtures(fixtures).is_err(),
            "malformed manifest must error, not be silently skipped"
        );
    }

    /// `[outputs]` is read independently of `[sources]` so the check can
    /// verify committed escript-recipe output bytes against the last recorded
    /// state.
    #[test]
    fn read_existing_hash_table_reads_sources_and_outputs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(".provenance.toml");
        std::fs::write(
            &path,
            "otp_version = \"29.1.2\"\n\
             generated_at = \"2026-01-01T00:00:00Z\"\n\n\
             [sources]\n\
             mod_a = \"aa\"\n\n\
             [outputs]\n\
             mod_a = \"bb\"\n",
        )
        .expect("write provenance");

        assert_eq!(
            read_existing_hash_table(&path, "sources"),
            HashMap::from([("mod_a".to_string(), "aa".to_string())])
        );
        assert_eq!(
            read_existing_hash_table(&path, "outputs"),
            HashMap::from([("mod_a".to_string(), "bb".to_string())])
        );
        assert!(read_existing_hash_table(&path, "absent").is_empty());
    }

    /// `escript_output_hashes` hashes each committed recipe output so a
    /// refresh records the exact bytes `check-fixture-provenance` later
    /// verifies. Stems without a committed `.beam` are skipped.
    #[test]
    fn escript_output_hashes_hash_committed_recipe_beams() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fixtures = dir.path();
        let recipe = fixtures.join("cover_gen");
        std::fs::create_dir(&recipe).expect("mkdir recipe");
        std::fs::write(recipe.join("gen.escript"), b"main(_) -> ok.\n").expect("write escript");
        std::fs::write(
            fixtures.join(ESCRIPT_FIXTURES_MANIFEST),
            "[recipes]\ncover_gen = [\"out_a\", \"out_b\"]\n",
        )
        .expect("write manifest");
        std::fs::write(fixtures.join("out_a.beam"), b"committed bytes").expect("write beam");

        let loc = FixtureLocation {
            label: "test",
            sources_dir: dir.path().join("sources"),
            fixtures_dir: fixtures.to_path_buf(),
        };
        let outputs = escript_output_hashes(&loc).expect("hash outputs");
        assert_eq!(
            outputs,
            vec![("out_a".to_string(), sha256_of_bytes(b"committed bytes"))],
            "only committed outputs are recorded; missing out_b.beam is skipped"
        );

        std::fs::write(fixtures.join("out_b.beam"), b"other bytes").expect("write beam");
        let outputs = escript_output_hashes(&loc).expect("hash outputs");
        assert_eq!(outputs.len(), 2);
        assert_eq!(outputs[0].0, "out_a");
        assert_eq!(outputs[1].0, "out_b");
        assert_eq!(outputs[1].1, sha256_of_bytes(b"other bytes"));
    }

    /// The `[outputs]` section renders a TOML table for recipe fixtures and
    /// stays empty for locations without an escript manifest, keeping the
    /// provenance of plain-`erlc` locations unchanged.
    #[test]
    fn outputs_section_is_empty_without_escript_fixtures() {
        assert_eq!(
            outputs_section(&[]).expect("empty outputs"),
            String::new(),
            "no escript fixtures -> no [outputs] section"
        );
        let section =
            outputs_section(&[("mod_a".to_string(), "bb".to_string())]).expect("render outputs");
        assert!(section.starts_with("\n[outputs]\n"), "got: {section:?}");
        assert!(section.contains("mod_a = \"bb\""), "got: {section:?}");
    }

    #[test]
    fn deep_fixture_comparison_accepts_identical_bytes() {
        assert_eq!(fixture_byte_mismatch(b"same beam", b"same beam"), None);
    }

    #[test]
    fn deep_fixture_comparison_reports_both_hashes_for_drift() {
        let (committed, generated) =
            fixture_byte_mismatch(b"stale beam", b"current beam").expect("bytes differ");

        assert_eq!(committed, sha256_of_bytes(b"stale beam"));
        assert_eq!(generated, sha256_of_bytes(b"current beam"));
        assert_ne!(committed, generated);
    }

    #[test]
    fn hash_only_refresh_rejects_a_changed_existing_erlang_source() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sources_dir = dir.path().join("sources");
        let fixtures_dir = dir.path().join("fixtures");
        std::fs::create_dir(&sources_dir).expect("sources dir");
        std::fs::create_dir(&fixtures_dir).expect("fixtures dir");
        std::fs::write(
            sources_dir.join("cfg_reload_driver.erl"),
            b"-module(cfg_reload_driver).\n%% changed source\n",
        )
        .expect("source");
        std::fs::write(fixtures_dir.join("cfg_reload_driver.beam"), b"stale beam").expect("beam");
        std::fs::write(
            fixtures_dir.join(".provenance.toml"),
            "otp_version = \"29.0.5\"\n\n[sources]\ncfg_reload_driver = \"old-source-hash\"\n",
        )
        .expect("provenance");
        let location = FixtureLocation {
            label: "test-fixtures",
            sources_dir,
            fixtures_dir,
        };

        let error = refresh_one_location(&location, dir.path())
            .expect_err("a source-only refresh would hide bytecode drift");

        assert!(error.contains("gen-fixtures"));
        assert!(error.contains("cfg_reload_driver.erl"));
    }

    #[test]
    fn hash_only_refresh_accepts_new_and_recipe_generated_fixtures() {
        assert!(
            ensure_refresh_does_not_bless_changed_source(
                "test-fixtures",
                "new_fixture",
                "erl",
                None,
                "new-source-hash",
            )
            .is_ok()
        );
        assert!(
            ensure_refresh_does_not_bless_changed_source(
                "test-fixtures",
                "assembly_fixture",
                "S",
                Some("old-recipe-hash"),
                "new-recipe-hash",
            )
            .is_ok()
        );
    }

    #[test]
    fn hash_only_refresh_rejects_a_changed_elixir_source() {
        let error = ensure_refresh_does_not_bless_changed_source(
            "test-fixtures",
            "Elixir.Sample",
            "ex",
            Some("old-source-hash"),
            "new-source-hash",
        )
        .unwrap_err();
        assert!(error.contains("Elixir.Sample.ex"), "{error}");
    }

    #[test]
    fn elixir_outputs_must_match_the_top_level_modules() {
        let dir = tempfile::tempdir().expect("tempdir");
        let source = dir.path().join("sample.ex");
        std::fs::write(
            &source,
            "defmodule Sample do\n  @moduledoc \"\"\"\n  defmodule Example do\n  end\n  \"\"\"\nend\n\
             defmodule Sample.Adapter do\nend\n",
        )
        .expect("source");
        let declared = elixir_modules_in_file(&source);
        assert_eq!(declared, ["Elixir.Sample", "Elixir.Sample.Adapter"]);

        let beam = |module: &str| dir.path().join(format!("{module}.beam"));
        std::fs::write(beam("Elixir.Sample"), b"").expect("beam");
        assert!(verify_elixir_outputs(&declared, dir.path()).is_err());
        std::fs::write(beam("Elixir.Sample.Adapter"), b"").expect("beam");
        verify_elixir_outputs(&declared, dir.path()).expect("both modules");
        std::fs::write(beam("Elixir.Sample.Undeclared"), b"").expect("beam");
        assert!(verify_elixir_outputs(&declared, dir.path()).is_err());
    }

    /// A source `elixirc` rejects leaves the committed beam as it was.
    #[test]
    #[ignore = "needs the mise-pinned Elixir; run with --ignored"]
    fn compile_ex_replaces_beams_only_on_success() {
        let root = workspace_root().expect("workspace");
        // Inside the workspace, so the recorded source path can be relative.
        let dir = tempfile::tempdir_in(root.join("crates/xtask")).expect("tempdir");
        let source = dir.path().join("sample.ex");
        let beam = dir.path().join("Elixir.FixtureSample.beam");
        std::fs::write(&beam, b"committed").expect("beam");

        std::fs::write(&source, "defmodule FixtureSample do\n").expect("source");
        assert!(compile_ex(&source, &root, dir.path()).is_err());
        assert_eq!(std::fs::read(&beam).expect("beam"), b"committed");

        std::fs::write(&source, "defmodule FixtureSample do\nend\n").expect("source");
        assert_eq!(compile_ex(&source, &root, dir.path()), Ok(1));
        assert!(std::fs::read(&beam).expect("beam").starts_with(b"FOR1"));
    }

    /// Happy path: `atomic_place_beam` lands the source bytes at `dest` when
    /// `dest` does not exist yet (the common case for a brand-new fixture).
    #[test]
    fn atomic_place_beam_creates_a_new_destination() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src = dir.path().join("staged.beam");
        let dest = dir.path().join("fresh.beam");
        std::fs::write(&src, b"new beam bytes").expect("write src");

        atomic_place_beam(&src, &dest).expect("placing a new destination must succeed");

        assert_eq!(std::fs::read(&dest).expect("read dest"), b"new beam bytes");
    }

    /// Crash-safety invariant: if the source can't be read, `atomic_place_beam`
    /// fails before ever touching `dest`, so a tracked fixture's existing
    /// bytes survive a failed swap untouched. This is the guarantee that
    /// replaces the previous copy-that-truncates-on-open behavior.
    #[test]
    fn atomic_place_beam_leaves_existing_destination_untouched_on_missing_source() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src = dir.path().join("does-not-exist.beam");
        let dest = dir.path().join("committed.beam");
        std::fs::write(&dest, b"committed beam bytes").expect("write dest");

        let result = atomic_place_beam(&src, &dest);

        assert!(
            result.is_err(),
            "a missing source must be reported as an error"
        );
        assert_eq!(
            std::fs::read(&dest).expect("read dest"),
            b"committed beam bytes",
            "a failed swap must never mutate the existing destination"
        );
    }

    /// A successful swap fully replaces stale destination bytes -- the normal
    /// recompile-and-update case.
    #[test]
    fn atomic_place_beam_replaces_stale_destination_bytes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src = dir.path().join("staged.beam");
        let dest = dir.path().join("committed.beam");
        std::fs::write(&src, b"fresh bytes").expect("write src");
        std::fs::write(&dest, b"stale bytes").expect("write dest");

        atomic_place_beam(&src, &dest).expect("swap must succeed");

        assert_eq!(std::fs::read(&dest).expect("read dest"), b"fresh bytes");
    }

    /// `compile_erl_with_retry` classifies a spawn failure (the process could
    /// not even be launched) as transient and retries on it.
    #[test]
    fn transient_spawn_failure_is_recognized() {
        let spawn_err = "spawning erlc for foo.erl: No such file or directory (os error 2)";
        let compile_err = "erlc failed for foo.erl:\nfoo.erl:3: syntax error before: '.'";

        assert!(is_transient_spawn_failure(spawn_err));
        assert!(!is_transient_spawn_failure(compile_err));
    }

    #[test]
    fn partition_erl_sources_keeps_module_mismatches_individual() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ordinary = dir.path().join("ordinary.erl");
        let versioned = dir.path().join("versioned_v2.erl");
        std::fs::write(&ordinary, "-module(ordinary).\n").expect("write ordinary");
        std::fs::write(&versioned, "-module(versioned).\n").expect("write versioned");

        let (batch, individual) =
            partition_erl_sources(&[ordinary.clone(), versioned.clone()]).unwrap();

        assert_eq!(batch, vec![ordinary]);
        assert_eq!(individual, vec![versioned]);
    }

    /// End-to-end crash-safety invariant against the real `erlc`: one broken
    /// source in a location must not corrupt its committed `.beam`, must not
    /// stop the location's other sources from compiling, and must not bless
    /// stale provenance for the location.
    ///
    /// Needs the `mise`-pinned OTP toolchain, so this is `#[ignore]`d like
    /// the rest of the toolchain-dependent suite; run explicitly with
    /// `cargo test -p xtask -- --ignored gen_one_location_survives_a_single_broken_source`.
    #[test]
    #[ignore = "needs the mise-pinned OTP toolchain (erlc)"]
    fn gen_one_location_survives_a_single_broken_source() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sources_dir = dir.path().join("sources");
        let fixtures_dir = dir.path().join("fixtures");
        std::fs::create_dir(&sources_dir).expect("sources dir");
        std::fs::create_dir(&fixtures_dir).expect("fixtures dir");

        std::fs::write(
            sources_dir.join("good_one.erl"),
            b"-module(good_one).\n-export([go/0]).\ngo() -> ok.\n",
        )
        .expect("write good_one.erl");
        std::fs::write(
            sources_dir.join("good_two.erl"),
            b"-module(good_two).\n-export([go/0]).\ngo() -> ok.\n",
        )
        .expect("write good_two.erl");
        std::fs::write(
            sources_dir.join("broken.erl"),
            b"-module(broken).\nthis is not valid erlang.\n",
        )
        .expect("write broken.erl");

        // Seed a "committed" .beam for the broken source. This must survive
        // the run byte-for-byte -- it stands in for a tracked fixture that a
        // transient or genuine compile failure must never delete or truncate.
        std::fs::write(
            fixtures_dir.join("broken.beam"),
            b"PRE-EXISTING COMMITTED BYTES",
        )
        .expect("seed committed beam");

        let loc = FixtureLocation {
            label: "scratch",
            sources_dir,
            fixtures_dir: fixtures_dir.clone(),
        };
        let workspace_root = workspace_root().expect("workspace root");
        let otp_version = verify_resolved_otp_version(&workspace_root).expect("pinned OTP version");

        let err = gen_one_location(&loc, &workspace_root, &otp_version, true)
            .expect_err("a broken source must be reported, not silently swallowed");

        assert!(
            err.contains("broken.erl"),
            "error must name the failed fixture: {err}"
        );
        assert!(
            err.contains("2 other"),
            "error must note the other fixtures that still compiled: {err}"
        );

        assert_eq!(
            std::fs::read(fixtures_dir.join("broken.beam")).expect("read broken.beam"),
            b"PRE-EXISTING COMMITTED BYTES",
            "a broken source must leave its committed .beam completely untouched"
        );
        assert!(
            fixtures_dir.join("good_one.beam").exists(),
            "a sibling source's failure must not stop good_one from compiling"
        );
        assert!(
            fixtures_dir.join("good_two.beam").exists(),
            "a sibling source's failure must not stop good_two from compiling"
        );
        assert!(
            !fixtures_dir.join(".provenance.toml").exists(),
            "a partial failure must not bless provenance for the location"
        );
    }
}
