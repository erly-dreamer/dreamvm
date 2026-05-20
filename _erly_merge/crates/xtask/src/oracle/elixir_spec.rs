//! Elixir-spec oracle generator (rizer-elixir-spec cross-language differential).
//!
//! Compiles the two fixture sources:
//!   - `elixir_spec_sample.ex`  (Elixir, via the mise-pinned `elixirc`)
//!   - `rizer_elixir_spec_sample.erl` (Erlang, via the mise-pinned `erlc`)
//!
//! and writes the resulting `.beam` files into
//! `crates/rizer-elixir-spec/tests/fixtures/`.
//!
//! The Rust oracle test (`tests/cross_language_oracle.rs`) then:
//!   1. Loads the Elixir .beam, runs `rizer-elixir-spec::parse` -> `SpecDb`.
//!   2. Loads the Erlang .beam, runs `rizer-spec::from_forms` -> `SpecDb`.
//!   3. For each declaration present in both (types, specs, callbacks),
//!      asserts the `TypeExpr` body / `FunctionType` clauses are structurally
//!      equivalent after anno erasure and variable-name normalisation.
//!
//! This validates the adapter + shared-grammar claim end-to-end.

use std::path::{Path, PathBuf};
use std::process::Command;

use super::shared::{otp_release, run_command, xtask_dir};

const EX_SOURCE_REL: &str = "crates/rizer-elixir-spec/tests/fixtures/elixir_spec_sample.ex";
const ERL_SOURCE_REL: &str = "crates/rizer-elixir-spec/tests/fixtures/rizer_elixir_spec_sample.erl";
const FIXTURES_REL: &str = "crates/rizer-elixir-spec/tests/fixtures";

/// Expected Elixir version prefix (must match `mise.toml` pin).
const ELIXIR_EXPECTED_PREFIX: &str = "Elixir 1.19.4";
fn workspace_root(dir: &Path) -> Result<PathBuf, String> {
    dir.ancestors()
        .find(|p| p.join("Cargo.toml").is_file() && p.join("crates").is_dir())
        .ok_or_else(|| "could not locate workspace root".to_string())
        .map(|p| p.to_path_buf())
}

fn verify_elixir_version() -> Result<String, String> {
    let mut cmd = Command::new("elixir");
    cmd.args(["--version"]);
    let stdout = run_command(&mut cmd, "elixir --version")?;
    let line = stdout
        .lines()
        .find(|l| l.starts_with("Elixir "))
        .map(str::trim)
        .unwrap_or_else(|| stdout.trim())
        .to_string();
    if !line.starts_with(ELIXIR_EXPECTED_PREFIX) {
        return Err(format!(
            "expected Elixir '{ELIXIR_EXPECTED_PREFIX}' but got '{line}'. \
             Run `mise install`."
        ));
    }
    Ok(line)
}

fn compile_ex(workspace_root: &Path, source_rel: &str, out_dir: &Path) -> Result<(), String> {
    let source = workspace_root.join(source_rel);
    let mut cmd = Command::new("mise");
    cmd.arg("exec")
        .arg("--")
        .arg("elixirc")
        .arg("-o")
        .arg(out_dir)
        .arg(&source)
        .env("ELIXIR_ERL_OPTIONS", "+fnu");
    let out = cmd
        .output()
        .map_err(|e| format!("spawning elixirc for {source_rel}: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "elixirc failed for {source_rel}:\n{}",
            stderr.trim()
        ));
    }
    Ok(())
}

fn compile_erl(workspace_root: &Path, source_rel: &str, out_dir: &Path) -> Result<(), String> {
    let source = workspace_root.join(source_rel);
    let mut cmd = Command::new("mise");
    cmd.arg("exec")
        .arg("--")
        .arg("erlc")
        .arg("+debug_info")
        .arg("-o")
        .arg(out_dir)
        .arg(&source);
    let out = cmd
        .output()
        .map_err(|e| format!("spawning erlc for {source_rel}: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("erlc failed for {source_rel}:\n{}", stderr.trim()));
    }
    Ok(())
}

/// Compile the Elixir and Erlang fixture sources and write the resulting
/// `.beam` files into `crates/rizer-elixir-spec/tests/fixtures/`.
///
/// This is the `gen-elixir-spec-oracle` xtask command. Requires the
/// mise-pinned Elixir and OTP toolchains.
pub fn gen_elixir_spec_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let workspace_root = workspace_root(&dir)?;
    let fixtures = workspace_root.join(FIXTURES_REL);

    let elixir_ver = verify_elixir_version()?;
    let otp_ver = otp_release()?;

    // Compile the Elixir fixture.
    compile_ex(&workspace_root, EX_SOURCE_REL, &fixtures)?;
    eprintln!(
        "compiled {} -> {}/Elixir.RizerElixirSpecSample.beam ({elixir_ver})",
        EX_SOURCE_REL,
        fixtures.display()
    );

    // Compile the Erlang fixture.
    compile_erl(&workspace_root, ERL_SOURCE_REL, &fixtures)?;
    eprintln!(
        "compiled {} -> {}/rizer_elixir_spec_sample.beam (OTP {otp_ver})",
        ERL_SOURCE_REL,
        fixtures.display()
    );

    eprintln!("gen-elixir-spec-oracle: ok");
    Ok(())
}
