//! Gleam cache fixtures (rizer-gleam-cache real-fixture corpus)
//!
//! Builds all five fixture .cache files from committed .gleam sources in
//! tests/fixtures/. Each source file is copied into a fresh gleam project in
//! a temp directory, built with `gleam build`, and the resulting .cache is
//! copied back to tests/fixtures/.
//!
//! Requires: `gleam` on PATH at version 1.15.x (mise-pinned).

use std::fs;
use std::process::Command;

use super::shared::{run_command, xtask_dir};

/// Generate the rizer-gleam-cache real-fixture corpus.
///
/// Builds all five fixtures from the committed .gleam source files in
/// `crates/rizer-gleam-cache/tests/fixtures/`. Each source is compiled via a
/// fresh `gleam new` project in a temp directory; the resulting `.cache` file
/// is copied back. Requires `gleam` at the 1.15.x version pinned in
/// `mise.toml`.
pub fn gen_gleam_cache_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join("crates/rizer-gleam-cache/tests/fixtures");

    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    // Verify Gleam version is 1.15.x.
    let gleam_version_out = run_command(Command::new("gleam").arg("--version"), "gleam --version")?;
    let gleam_version_str = gleam_version_out.trim().to_string();
    if !gleam_version_str.starts_with("gleam 1.15") {
        return Err(format!(
            "expected Gleam 1.15.x but got '{gleam_version_str}'. \
             Set MISE_GLEAM_VERSION or run `mise install` to pin 1.15.0.",
        ));
    }
    eprintln!("gen-gleam-cache-fixtures: Gleam version: {gleam_version_str}");

    // All five fixtures: built from committed .gleam source files.
    // The .gleam source files are committed in tests/fixtures/. We copy
    // each into a fresh gleam project in /tmp, build it, and copy the
    // resulting .cache back.
    for (gleam_src, project_name, cache_name) in &[
        (
            "gleam_stdlib_option.gleam",
            "rizer_fixture_option",
            "gleam_stdlib_option.cache",
        ),
        (
            "gleam_stdlib_result.gleam",
            "rizer_fixture_result",
            "gleam_stdlib_result.cache",
        ),
        ("gleam_external.gleam", "extfixture", "gleam_external.cache"),
        ("gleam_internal.gleam", "intfixture", "gleam_internal.cache"),
        ("gleam_records.gleam", "recfixture", "gleam_records.cache"),
    ] {
        let src_gleam = fixtures_dest.join(gleam_src);
        if !src_gleam.exists() {
            return Err(format!(
                "source file {} not found; it should be committed in tests/fixtures/",
                src_gleam.display()
            ));
        }

        eprintln!("gen-gleam-cache-fixtures: building {project_name} ...");
        let cache_bytes = build_gleam_fixture_project(project_name, &src_gleam)?;
        let dest = fixtures_dest.join(cache_name);
        fs::write(&dest, &cache_bytes).map_err(|e| format!("writing {}: {e}", dest.display()))?;
        eprintln!(
            "gen-gleam-cache-fixtures: wrote {} ({} bytes)",
            dest.display(),
            cache_bytes.len()
        );
    }

    eprintln!(
        "gen-gleam-cache-fixtures: 5 fixtures written to {}",
        fixtures_dest.display()
    );
    Ok(())
}

/// Build a one-module gleam project in /tmp, copy the source file in as
/// `src/<project_name>.gleam`, run `gleam build`, and return the .cache bytes.
fn build_gleam_fixture_project(
    project_name: &str,
    source_path: &std::path::Path,
) -> Result<Vec<u8>, String> {
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;

    // `gleam new` the project.
    run_command(
        Command::new("gleam")
            .args(["new", project_name])
            .current_dir(tmpdir.path()),
        &format!("gleam new {project_name}"),
    )?;

    let project_dir = tmpdir.path().join(project_name);

    // Overwrite the main module with the committed source file.
    let src_dest = project_dir
        .join("src")
        .join(format!("{project_name}.gleam"));
    let source_content = fs::read_to_string(source_path)
        .map_err(|e| format!("reading source {}: {e}", source_path.display()))?;
    fs::write(&src_dest, &source_content)
        .map_err(|e| format!("writing {}: {e}", src_dest.display()))?;

    // `gleam build`.
    run_command(
        Command::new("gleam").arg("build").current_dir(&project_dir),
        &format!("gleam build ({project_name})"),
    )?;

    // Find and read the .cache artefact.
    let cache_path = project_dir
        .join("build/dev/erlang")
        .join(project_name)
        .join("_gleam_artefacts")
        .join(format!("{project_name}.cache"));

    fs::read(&cache_path).map_err(|e| format!("reading cache {}: {e}", cache_path.display()))
}
