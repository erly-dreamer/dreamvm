//! Enforce that tests resolve BEAM engines explicitly, never from `PATH`.
//!
//! DREAM ships multi-call compatibility entries named `erl`, `erlc`, `escript`,
//! `elixir`, `iex`, `mix`, and `ct_run`, and deliberately places its own link
//! directory first on `PATH` so Mix's parallel compiler finds the right child.
//! A test that spawns one of those by bare name therefore gets whichever engine
//! the ambient environment happens to offer -- possibly DREAM itself, possibly
//! an unpinned OTP. Both failures are silent: the test passes and proves
//! nothing.
//!
//! `dreamvm-test-toolchain` is the one place allowed to resolve an engine from
//! the environment, and it checks the release against the pin and (for oracles)
//! `emu_flavor` against `jit`. Everything else must spawn an absolute path
//! obtained from an `OtpInstallation` / `ElixirInstallation`.

use std::fs;
use std::path::{Path, PathBuf};

/// Bare engine names that must never be spawned from `PATH` by a test.
const ENGINE_BINARIES: &[&str] = &[
    "erl", "erlc", "escript", "elixir", "elixirc", "iex", "mix", "ct_run", "dialyzer", "run_erl",
    "to_erl", "rebar3", "gleam",
];

/// Files permitted to spawn a bare engine name, each for a stated reason.
///
/// This is an allowlist of *legitimate* sites, not a migration backlog: every
/// entry is production or build tooling whose job is to consult the ambient
/// environment. A new test must not be added here.
const AMBIENT_RESOLUTION_ALLOWED: &[(&str, &str)] = &[
    (
        "crates/dreamvm-test-toolchain/src/lib.rs",
        "the resolver itself: this is the one sanctioned PATH query",
    ),
    (
        "crates/dreamvm-cli/src/doctor_cmd.rs",
        "doctor reports what the ambient environment offers, which is its purpose",
    ),
    (
        "crates/dreamvm-cli/build.rs",
        "build-time discovery of the installation to embed",
    ),
    (
        "crates/dreamvm-host-runtime/src/child_commands.rs",
        "the production child-command resolver, whose policy is its own contract",
    ),
    (
        "crates/xtask/src/regen_canonical.rs",
        "starts an epmd daemon; not an oracle invocation",
    ),
    (
        "crates/xtask/src/oracle/messaging.rs",
        "starts an epmd daemon; not an oracle invocation",
    ),
    (
        "crates/dreamvm-cli/tests/dreamvm_link_windows.rs",
        "asserts that DREAM's own generated erl.exe dispatches by bare name, \
         with PATH set explicitly to the temporary link directory: resolving \
         DREAM here is the assertion, not the hazard",
    ),
];

/// A path under mise's install tree. A test that names one pins a release by
/// directory instead of asking the toolchain crate, so it keeps running
/// against a superseded install after the pin moves.
const MISE_INSTALLS: &str = ".local/share/mise/installs/";

/// Whether a non-comment line of a test file hardcodes a mise install path.
fn hardcodes_mise_install(normalized_path: &str, line: &str) -> bool {
    let in_tests = normalized_path.starts_with("crates/") && normalized_path.contains("/tests/");
    in_tests && line.contains(MISE_INSTALLS)
}

/// Reject bare-name engine spawns outside the sanctioned resolver.
pub(crate) fn cmd_check_toolchain_resolution() -> Result<(), String> {
    let mut rust_files = Vec::new();
    collect_rust_files(Path::new("crates"), &mut rust_files)?;
    rust_files.sort();

    let patterns: Vec<String> = ENGINE_BINARIES
        .iter()
        .map(|name| format!("Command::new(\"{name}\")"))
        .collect();

    let mut violations = Vec::new();
    for path in rust_files {
        let normalized = path.to_string_lossy().replace('\\', "/");
        if AMBIENT_RESOLUTION_ALLOWED
            .iter()
            .any(|(allowed, _)| normalized == *allowed)
        {
            continue;
        }
        let source = fs::read_to_string(&path)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        for (lineno, line) in source.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") || trimmed.starts_with("//!") {
                continue;
            }
            if let Some(pattern) = patterns
                .iter()
                .find(|pattern| line.contains(pattern.as_str()))
            {
                violations.push(format!("  {}:{} {pattern}", normalized, lineno + 1));
            }
            if hardcodes_mise_install(&normalized, line) {
                violations.push(format!("  {}:{} {MISE_INSTALLS}", normalized, lineno + 1));
            }
        }
    }

    if violations.is_empty() {
        eprintln!(
            "check-toolchain-resolution: ok ({} engine names guarded, {} sanctioned ambient sites)",
            ENGINE_BINARIES.len(),
            AMBIENT_RESOLUTION_ALLOWED.len()
        );
        return Ok(());
    }

    Err(format!(
        "engine binaries spawned from PATH instead of an explicit installation:\n{}\n\n\
         DREAM ships compatibility entries under these exact names and puts its own link \
         directory first on PATH, so a bare-name spawn can silently be DREAM -- a differential \
         that compares DREAM against itself passes while proving nothing.\n\
         Resolve through dreamvm_test_toolchain (OtpInstallation::executable / \
         ElixirInstallation) and spawn the absolute path instead. A test must not name \
         a path under .local/share/mise/installs/ either: use support::otp_root().",
        violations.join("\n")
    ))
}

fn collect_rust_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name == "target") {
                continue;
            }
            collect_rust_files(&path, out)?;
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::hardcodes_mise_install;

    #[test]
    fn a_test_naming_a_mise_install_directory_is_rejected() {
        let line = r#"let root = home.join(".local/share/mise/installs/erlang/29.0.5");"#;
        assert!(hardcodes_mise_install(
            "crates/dreamvm-cli/tests/dream_example_diff.rs",
            line
        ));
    }

    #[test]
    fn production_and_tooling_sources_may_name_the_install_tree() {
        let line = r#"let root = home.join(".local/share/mise/installs/erlang/29.0.5");"#;
        assert!(!hardcodes_mise_install("crates/xtask/src/doctor.rs", line));
        assert!(!hardcodes_mise_install(
            "crates/dreamvm-cli/src/doctor_cmd.rs",
            line
        ));
    }

    #[test]
    fn an_unrelated_test_line_is_accepted() {
        assert!(!hardcodes_mise_install(
            "crates/dreamvm-cli/tests/dream_example_diff.rs",
            "let root = support::otp_root();"
        ));
    }
}
