use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

const OTP_MATRIX_REL: &str = "otp-matrix.toml";
const MISE_TOML_REL: &str = "mise.toml";

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OtpMatrix {
    pub(crate) canonical: Canonical,
    #[serde(rename = "erlang")]
    pub(crate) erlang_rows: Vec<ErlangRow>,
    #[serde(rename = "elixir", default)]
    pub(crate) elixir_rows: Vec<ElixirRow>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Canonical {
    pub(crate) erlang: String,
    pub(crate) elixir: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ErlangRow {
    pub(crate) major: u32,
    pub(crate) version: String,
}

impl ErlangRow {
    pub(crate) fn tool(&self) -> String {
        format!("erlang@{}", self.version)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ElixirRow {
    pub(crate) erlang: String,
    pub(crate) elixir: String,
}

impl ElixirRow {
    pub(crate) fn erlang_tool(&self) -> String {
        format!("erlang@{}", self.erlang)
    }

    pub(crate) fn elixir_tool(&self) -> String {
        format!("elixir@{}", self.elixir)
    }
}

pub(crate) fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("xtask lives under <workspace>/crates/xtask")
        .to_path_buf()
}

pub(crate) fn load() -> Result<OtpMatrix, String> {
    let path = workspace_root().join(OTP_MATRIX_REL);
    let text = fs::read_to_string(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display()))
}

pub(crate) fn check() -> Result<(), String> {
    let matrix = load()?;
    validate_matrix_shape(&matrix)?;
    validate_canonical_against_mise(&matrix)?;
    validate_installed_erlangs(&matrix)?;
    Ok(())
}

fn validate_matrix_shape(matrix: &OtpMatrix) -> Result<(), String> {
    if matrix.erlang_rows.is_empty() {
        return Err("otp-matrix.toml has no [[erlang]] rows".to_string());
    }

    let canonical_major = major_from_version(&matrix.canonical.erlang)?;
    let mut prev_major = None;
    let mut saw_canonical_peer_major = false;

    for row in &matrix.erlang_rows {
        if row.major == 0 {
            return Err("otp-matrix.toml contains OTP major 0".to_string());
        }
        if let Some(prev) = prev_major
            && row.major <= prev
        {
            return Err(format!(
                "otp-matrix.toml [[erlang]] rows must be sorted by increasing major: \
                 saw {} after {prev}",
                row.major
            ));
        }
        prev_major = Some(row.major);

        validate_exact_version(row.major, &row.version)?;
        if row.major == canonical_major {
            saw_canonical_peer_major = true;
        }
    }

    if !saw_canonical_peer_major {
        return Err(format!(
            "canonical Erlang {} has major {canonical_major}, but otp-matrix.toml has no peer row for that major",
            matrix.canonical.erlang
        ));
    }

    validate_elixir_rows(matrix)?;

    Ok(())
}

fn validate_elixir_rows(matrix: &OtpMatrix) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for row in &matrix.elixir_rows {
        let Some(erlang_row) = matrix
            .erlang_rows
            .iter()
            .find(|erlang| erlang.version == row.erlang)
        else {
            return Err(format!(
                "Elixir matrix row uses Erlang {}, but no [[erlang]] row has that exact version",
                row.erlang
            ));
        };
        if !seen.insert(row.erlang.as_str()) {
            return Err(format!(
                "Elixir matrix has more than one row for Erlang {}",
                row.erlang
            ));
        }
        let suffix = format!("-otp-{}", erlang_row.major);
        if !row.elixir.ends_with(&suffix) {
            return Err(format!(
                "Elixir version {} must be compiled for OTP {} and end with {suffix}",
                row.elixir, erlang_row.major
            ));
        }
        if row.elixir.contains('@') || row.elixir.contains(char::is_whitespace) {
            return Err(format!(
                "Elixir version {:?} must be an exact version, not a tool alias",
                row.elixir
            ));
        }
    }
    for row in &matrix.erlang_rows {
        if !seen.contains(row.version.as_str()) {
            return Err(format!(
                "Elixir matrix must name one row for Erlang {}",
                row.version
            ));
        }
    }
    Ok(())
}

fn validate_exact_version(expected_major: u32, version: &str) -> Result<(), String> {
    if version.contains('@') || version.contains(char::is_whitespace) {
        return Err(format!(
            "Erlang version {version:?} must be an exact version, not a tool alias"
        ));
    }
    if version.contains("rc") {
        return Err(format!(
            "Erlang version {version:?} must be a stable exact version, not a release candidate"
        ));
    }
    if !version.contains('.') {
        return Err(format!(
            "Erlang version {version:?} must include a minor component"
        ));
    }
    let actual_major = major_from_version(version)?;
    if actual_major != expected_major {
        return Err(format!(
            "Erlang version {version:?} has major {actual_major}, but matrix row declares {expected_major}"
        ));
    }
    Ok(())
}

fn major_from_version(version: &str) -> Result<u32, String> {
    let Some((major, _rest)) = version.split_once('.') else {
        return Err(format!(
            "Erlang version {version:?} has no major/minor separator"
        ));
    };
    major
        .parse::<u32>()
        .map_err(|e| format!("Erlang version {version:?} has invalid major: {e}"))
}

fn validate_canonical_against_mise(matrix: &OtpMatrix) -> Result<(), String> {
    #[derive(Deserialize)]
    struct MiseToml {
        tools: MiseTools,
    }

    #[derive(Deserialize)]
    struct MiseTools {
        erlang: String,
        elixir: String,
    }

    let path = workspace_root().join(MISE_TOML_REL);
    let text = fs::read_to_string(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let mise: MiseToml =
        toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display()))?;

    if mise.tools.erlang != matrix.canonical.erlang {
        return Err(format!(
            "otp-matrix.toml canonical Erlang {} does not match mise.toml erlang {}",
            matrix.canonical.erlang, mise.tools.erlang
        ));
    }
    if mise.tools.elixir != matrix.canonical.elixir {
        return Err(format!(
            "otp-matrix.toml canonical Elixir {} does not match mise.toml elixir {}",
            matrix.canonical.elixir, mise.tools.elixir
        ));
    }

    Ok(())
}

fn validate_installed_erlangs(matrix: &OtpMatrix) -> Result<(), String> {
    for row in &matrix.erlang_rows {
        let output = Command::new("mise")
            .args([
                "exec",
                &row.tool(),
                "--",
                "erl",
                "-noshell",
                "-eval",
                "io:format(\"~s~n\", [erlang:system_info(otp_release)]), init:stop().",
            ])
            .output()
            .map_err(|e| format!("spawning mise for OTP {}: {e}", row.version))?;

        if !output.status.success() {
            return Err(format!(
                "mise exec {} failed; install with `mise install {}`\nstderr:\n{}",
                row.tool(),
                row.tool(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }

        let stdout = String::from_utf8(output.stdout)
            .map_err(|e| format!("OTP {} release output was not UTF-8: {e}", row.version))?;
        let actual = stdout
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .ok_or_else(|| format!("{} produced no otp_release output", row.tool()))?;
        if actual != row.major.to_string() {
            return Err(format!(
                "{} reported otp_release {actual:?}, expected {:?}",
                row.tool(),
                row.major.to_string()
            ));
        }
    }

    for row in &matrix.elixir_rows {
        let erlang_major = major_from_version(&row.erlang)?;
        let output = Command::new("mise")
            .args([
                "exec",
                &row.erlang_tool(),
                &row.elixir_tool(),
                "--",
                "elixirc",
                "--version",
            ])
            .output()
            .map_err(|e| format!("spawning mise for Elixir {}: {e}", row.elixir))?;

        if !output.status.success() {
            return Err(format!(
                "mise exec {} {} failed; install with `mise install {} {}`\nstderr:\n{}",
                row.erlang_tool(),
                row.elixir_tool(),
                row.erlang_tool(),
                row.elixir_tool(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }

        let stdout = String::from_utf8(output.stdout)
            .map_err(|e| format!("Elixir {} version output was not UTF-8: {e}", row.elixir))?;
        let elixir_display_version = row.elixir.trim_end_matches(&format!("-otp-{erlang_major}"));
        if !stdout.contains(&format!("Elixir {elixir_display_version}")) {
            return Err(format!(
                "{} reported unexpected version output:\n{}",
                row.elixir_tool(),
                stdout.trim()
            ));
        }
        if !stdout.contains(&format!("compiled with Erlang/OTP {erlang_major}")) {
            return Err(format!(
                "{} is not compiled for OTP {erlang_major}:\n{}",
                row.elixir_tool(),
                stdout.trim()
            ));
        }
    }

    Ok(())
}
