//! Shared helpers used by every oracle module.
//!
//! All helpers here are `pub(super)` so per-crate modules in `oracle/`
//! can access them via `use super::shared::*;`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

pub(super) fn xtask_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Deserialize a `[[input]]`-array TOML into a typed vector.
pub(super) fn load_inputs<T>(path: &Path) -> Result<Vec<T>, String>
where
    T: serde::de::DeserializeOwned,
{
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct File<T> {
        input: Vec<T>,
    }

    let text = fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let parsed: File<T> =
        toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display()))?;
    if parsed.input.is_empty() {
        return Err(format!(
            "no inputs declared in {}; refusing to write empty oracle",
            path.display()
        ));
    }
    Ok(parsed.input)
}

/// Run a configured `Command` and return its stdout as a String,
/// bailing out cleanly on non-zero exit or non-UTF-8 output.
pub(super) fn run_command(cmd: &mut Command, what: &str) -> Result<String, String> {
    let out = cmd.output().map_err(|e| format!("spawning {what}: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("{what} exited non-zero: {}", stderr.trim()));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("{what} output not UTF-8: {e}"))
}

/// Spawn a probe process, write each line to its stdin, and collect
/// its stdout. The probe must produce one stdout line per stdin line
/// (excluding empty lines).
pub(super) fn run_probe(mut cmd: Command, stdin_lines: &[String]) -> Result<Vec<String>, String> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| format!("spawning probe: {e}"))?;

    {
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| "probe stdin not piped".to_string())?;
        for line in stdin_lines {
            writeln!(stdin, "{line}").map_err(|e| format!("writing to probe stdin: {e}"))?;
        }
    }

    let out = child
        .wait_with_output()
        .map_err(|e| format!("waiting for probe: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("probe exited non-zero: {}", stderr.trim()));
    }

    let stdout =
        String::from_utf8(out.stdout).map_err(|e| format!("probe output not UTF-8: {e}"))?;
    let lines: Vec<String> = stdout
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.to_string())
        .collect();
    if lines.len() != stdin_lines.len() {
        return Err(format!(
            "expected {} probe output lines, got {} -- stderr was: {}",
            stdin_lines.len(),
            lines.len(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(lines)
}

/// Render a vector of serializable entries as a TOML body in the
/// `[[entry]]` array shape. Struct field order is preserved by
/// going through serde's struct serializer rather than through a
/// `toml::Value` (Tables alphabetise on the way through).
pub(super) fn render_body<T: Serialize>(entries: Vec<T>) -> Result<String, String> {
    #[derive(Serialize)]
    struct Wrap<T> {
        entry: Vec<T>,
    }
    toml::to_string(&Wrap { entry: entries }).map_err(|e| format!("rendering oracle TOML: {e}"))
}

/// Write a provenance header followed by the rendered TOML body.
pub(super) fn write_oracle_file(path: &Path, header: &str, body: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    let mut content = String::with_capacity(header.len() + body.len() + 1);
    content.push_str(header);
    content.push('\n');
    content.push_str(body);
    fs::write(path, content).map_err(|e| format!("writing {}: {e}", path.display()))?;
    Ok(())
}

/// Spawn a probe process, write the full `stdin_blob` at once, and
/// collect its stdout. Expects exactly `expected_count` non-empty
/// output lines. Used by the erl-ast oracle where each stdin "item"
/// is a multi-line block rather than a single line.
pub(super) fn run_probe_blob(
    mut cmd: Command,
    stdin_blob: &str,
    expected_count: usize,
) -> Result<Vec<String>, String> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| format!("spawning probe: {e}"))?;

    {
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| "probe stdin not piped".to_string())?;
        stdin
            .write_all(stdin_blob.as_bytes())
            .map_err(|e| format!("writing to probe stdin: {e}"))?;
    }

    let out = child
        .wait_with_output()
        .map_err(|e| format!("waiting for probe: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("probe exited non-zero: {}", stderr.trim()));
    }

    let stdout =
        String::from_utf8(out.stdout).map_err(|e| format!("probe output not UTF-8: {e}"))?;
    let lines: Vec<String> = stdout
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.to_string())
        .collect();
    if lines.len() != expected_count {
        return Err(format!(
            "expected {expected_count} probe output lines, got {} -- stderr was: {}",
            lines.len(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(lines)
}

pub(super) fn otp_release() -> Result<String, String> {
    let matrix = crate::otp_matrix::load()?;
    otp_release_for(&matrix.canonical.erlang)
}

/// Build a `Command` that runs `program` under the canonical mise-
/// pinned Erlang version (`mise exec erlang@<canonical> -- <program>`).
/// Used by oracle generators that need the pinned OTP toolchain
/// (e.g. resolving `libei` paths via `code:root_dir()`).
pub(super) fn mise_exec_for_canonical(program: &str) -> Result<Command, String> {
    let matrix = crate::otp_matrix::load()?;
    Ok(mise_exec(&matrix.canonical.erlang, program))
}

pub(super) fn verify_elixir_version() -> Result<String, String> {
    let matrix = crate::otp_matrix::load()?;
    let elixir_display = matrix
        .canonical
        .elixir
        .split_once("-otp-")
        .map(|(version, _otp)| version)
        .ok_or_else(|| {
            format!(
                "canonical Elixir version {:?} must include an -otp-<major> suffix",
                matrix.canonical.elixir
            )
        })?;
    let expected_prefix = format!("Elixir {elixir_display}");
    let mut cmd = mise_exec_elixir(&matrix.canonical.erlang, &matrix.canonical.elixir, "elixir");
    cmd.args(["--version"]);
    let stdout = run_command(&mut cmd, "elixir --version")?;
    let line = stdout
        .lines()
        .find(|l| l.starts_with("Elixir "))
        .map(str::trim)
        .unwrap_or_else(|| stdout.trim())
        .to_string();
    if !line.starts_with(&expected_prefix) {
        return Err(format!(
            "expected '{expected_prefix}' but got '{line}'. \
             Run `mise install` to pin the version declared in otp-matrix.toml."
        ));
    }
    Ok(line)
}

/// Build a `Command` that runs `program` (e.g. `escript`, `erl`) under
/// the requested mise-managed Erlang version via `mise exec
/// erlang@<vsn> -- <program>`.
///
/// Used by gen commands that opt into multi-OTP fixture support per
/// `docs/stewardship/multi-otp-fixtures.md`. The returned `Command`
/// is preconfigured with the right binary and a partial argv (the
/// caller appends scenario / dest-dir / per-call args after).
///
/// `vsn` is a full mise version spec like `"28.3"` or `"27.2"`. The
/// caller is responsible for ensuring the version is installed
/// locally (`mise install` reads `mise.toml`).
pub(super) fn mise_exec(vsn: &str, program: &str) -> Command {
    let mut cmd = Command::new("mise");
    cmd.arg("exec")
        .arg(format!("erlang@{vsn}"))
        .arg("--")
        .arg(program);
    cmd
}

/// Build a `Command` that runs `program` under the requested
/// mise-managed Erlang + Elixir pair via
/// `mise exec erlang@<erlang_vsn> elixir@<elixir_vsn> -- <program>`.
///
/// Both version specs are full mise version strings
/// (e.g. `"29.0.1"`, `"1.20.0-rc.6-otp-29"`). Callers append
/// further args after receiving the `Command`.
pub(super) fn mise_exec_elixir(erlang_vsn: &str, elixir_vsn: &str, program: &str) -> Command {
    let mut cmd = Command::new("mise");
    cmd.arg("exec")
        .arg(format!("erlang@{erlang_vsn}"))
        .arg(format!("elixir@{elixir_vsn}"))
        .arg("--")
        .arg(program);
    cmd
}

/// Resolve the OTP major-release string for a mise version.
///
/// Runs `mise exec erlang@<vsn> -- erl -noshell -eval 'io:format("~s~n", [erlang:system_info(otp_release)]), init:stop().'`
/// and returns the trimmed stdout. The major-release form (`"28"`,
/// `"27"`) is what `otp-<major>/` fixture subdirectories use per
/// the multi-otp-fixtures stewardship doc.
pub(super) fn otp_release_for(vsn: &str) -> Result<String, String> {
    let mut cmd = mise_exec(vsn, "erl");
    cmd.args([
        "-noshell",
        "-eval",
        "io:format(\"~s~n\", [erlang:system_info(otp_release)]), init:stop().",
    ]);
    Ok(run_command(&mut cmd, &format!("erl@{vsn}"))?
        .trim()
        .to_string())
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    #[test]
    fn file_wrapper_rejects_unknown_fields() {
        // File<T> carries deny_unknown_fields; a TOML with an extra top-level
        // key must fail deserialization.
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Inner {
            #[allow(dead_code)]
            val: String,
        }

        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct File<T> {
            #[allow(dead_code)]
            input: Vec<T>,
        }

        let bad_toml = "[[input]]\nval = \"ok\"\n\n[unknown_top_level]\nx = 1\n";
        let result: Result<File<Inner>, _> = toml::from_str(bad_toml);
        assert!(
            result.is_err(),
            "File<T> with deny_unknown_fields must reject unknown top-level keys"
        );
    }
}
