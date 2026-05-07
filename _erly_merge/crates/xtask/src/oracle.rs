//! Oracle generation: drives canonical implementations against
//! curated input sets and writes the committed oracle files.
//!
//! See ADR 0008 for the discipline. Per-language probe sources
//! (`oracles/<crate>/probe.erl`, `probe.exs`, etc.) and curated
//! input lists (`oracles/<crate>/inputs.toml`) live alongside this
//! module so each language's logic stays in its own file.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

const ATOM_PROBE_REL: &str = "oracles/atom/probe.erl";
const ATOM_INPUTS_REL: &str = "oracles/atom/inputs.toml";
const ATOM_ORACLE_REL: &str = "../rizer-symbols/tests/fixtures/atom_oracle.toml";

const ELIXIR_MODULE_PROBE_REL: &str = "oracles/elixir-module/probe.exs";
const ELIXIR_MODULE_INPUTS_REL: &str = "oracles/elixir-module/inputs.toml";
const ELIXIR_MODULE_ORACLE_REL: &str = "../rizer-symbols/tests/fixtures/elixir_module_oracle.toml";

pub fn gen_atom_oracle() -> Result<(), String> {
    let xtask_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let probe = xtask_dir.join(ATOM_PROBE_REL);
    let inputs_path = xtask_dir.join(ATOM_INPUTS_REL);
    let output_path = xtask_dir.join(ATOM_ORACLE_REL);

    let inputs = load_inputs(&inputs_path)?;
    if inputs.is_empty() {
        return Err(format!(
            "no inputs declared in {}; refusing to write empty oracle",
            inputs_path.display()
        ));
    }

    let release = otp_release()?;
    let rows = drive_probe(&probe, &inputs)?;
    let body = render_oracle(&rows, &release)?;
    write_oracle(&output_path, &body)?;
    eprintln!(
        "wrote {} oracle entries to {} (OTP {release})",
        rows.len(),
        output_path.display()
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Input file schema
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct InputsFile {
    input: Vec<InputEntry>,
}

#[derive(Debug, Deserialize)]
struct InputEntry {
    description: String,
    encoding: String,
    hex_input: Option<String>,
    repeat_unit: Option<String>,
    repeat_count: Option<usize>,
}

impl InputEntry {
    fn hex_bytes(&self) -> Result<String, String> {
        match (&self.hex_input, &self.repeat_unit, self.repeat_count) {
            (Some(direct), None, None) => Ok(direct.to_uppercase()),
            (None, Some(unit), Some(n)) => Ok(unit.to_uppercase().repeat(n)),
            _ => Err(format!(
                "input {:?}: must declare either `hex_input` or `repeat_unit + repeat_count`",
                self.description
            )),
        }
    }
}

fn load_inputs(path: &Path) -> Result<Vec<InputEntry>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let parsed: InputsFile =
        toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display()))?;
    Ok(parsed.input)
}

// ---------------------------------------------------------------------------
// Probe orchestration
// ---------------------------------------------------------------------------

fn otp_release() -> Result<String, String> {
    let out = Command::new("erl")
        .args([
            "-noshell",
            "-eval",
            "io:format(\"~s~n\", [erlang:system_info(otp_release)]), init:stop().",
        ])
        .output()
        .map_err(|e| format!("spawning erl: {e}"))?;
    if !out.status.success() {
        return Err("erl exited non-zero while reading otp_release".to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn drive_probe(probe: &Path, inputs: &[InputEntry]) -> Result<Vec<OracleRow>, String> {
    let mut child = Command::new("escript")
        .arg(probe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawning escript {}: {e}", probe.display()))?;

    let mut sent: Vec<(String, String, String)> = Vec::with_capacity(inputs.len());
    {
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| "escript stdin not piped".to_string())?;
        for entry in inputs {
            let hex = entry.hex_bytes()?;
            writeln!(stdin, "{hex}\t{}", entry.encoding)
                .map_err(|e| format!("writing to escript stdin: {e}"))?;
            sent.push((entry.description.clone(), hex, entry.encoding.clone()));
        }
    }

    let out = child
        .wait_with_output()
        .map_err(|e| format!("waiting for escript: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("escript exited non-zero: {stderr}"));
    }

    let stdout =
        String::from_utf8(out.stdout).map_err(|e| format!("escript output not UTF-8: {e}"))?;
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.is_empty()).collect();
    if lines.len() != inputs.len() {
        return Err(format!(
            "expected {} probe output lines, got {} -- stderr was: {}",
            inputs.len(),
            lines.len(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let mut rows = Vec::with_capacity(inputs.len());
    for ((description, expected_hex, expected_enc), line) in sent.iter().zip(&lines) {
        let parsed = parse_probe_line(line)?;
        if parsed.input_hex != *expected_hex || parsed.encoding != *expected_enc {
            return Err(format!(
                "probe output mismatch for {description:?}: got {}/{}, expected {expected_hex}/{expected_enc}",
                parsed.input_hex, parsed.encoding,
            ));
        }
        rows.push(OracleRow {
            description: description.clone(),
            ..parsed
        });
    }

    rows.sort_by(|a, b| a.description.cmp(&b.description));
    Ok(rows)
}

#[derive(Debug)]
struct OracleRow {
    description: String,
    input_hex: String,
    encoding: String,
    outcome: Outcome,
}

#[derive(Debug)]
enum Outcome {
    Ok { output_hex: String },
    Error { reason: String },
}

fn parse_probe_line(line: &str) -> Result<OracleRow, String> {
    let parts: Vec<&str> = line.splitn(3, '\t').collect();
    if parts.len() != 3 {
        return Err(format!("malformed probe line: {line:?}"));
    }
    let outcome = if let Some(rest) = parts[2].strip_prefix("ok:") {
        Outcome::Ok {
            output_hex: rest.to_string(),
        }
    } else if let Some(rest) = parts[2].strip_prefix("error:") {
        Outcome::Error {
            reason: rest.to_string(),
        }
    } else {
        return Err(format!(
            "expected `ok:` or `error:` prefix in {:?}",
            parts[2]
        ));
    };
    Ok(OracleRow {
        description: String::new(),
        input_hex: parts[0].to_string(),
        encoding: parts[1].to_string(),
        outcome,
    })
}

// ---------------------------------------------------------------------------
// Oracle TOML rendering
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct OracleFile {
    #[serde(rename = "entry")]
    entries: Vec<OracleEntry>,
}

#[derive(Serialize)]
struct OracleEntry {
    description: String,
    input_hex: String,
    encoding: String,
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

fn render_oracle(rows: &[OracleRow], otp_release: &str) -> Result<String, String> {
    let entries: Vec<OracleEntry> = rows
        .iter()
        .map(|r| match &r.outcome {
            Outcome::Ok { output_hex } => OracleEntry {
                description: r.description.clone(),
                input_hex: r.input_hex.clone(),
                encoding: r.encoding.clone(),
                outcome: "ok",
                output_hex: Some(output_hex.clone()),
                reason: None,
            },
            Outcome::Error { reason } => OracleEntry {
                description: r.description.clone(),
                input_hex: r.input_hex.clone(),
                encoding: r.encoding.clone(),
                outcome: "error",
                output_hex: None,
                reason: Some(reason.clone()),
            },
        })
        .collect();

    let body = toml::to_string(&OracleFile { entries })
        .map_err(|e| format!("rendering oracle TOML: {e}"))?;

    let mut out = String::new();
    out.push_str("# atom_oracle.toml -- committed differential oracle for rizer_symbols::Atom\n");
    out.push_str("#\n");
    out.push_str("# DO NOT HAND-EDIT. Regenerate with:\n");
    out.push_str("#   cargo xtask gen-atom-oracle\n");
    out.push_str("#\n");
    out.push_str(&format!("# OTP release: {otp_release}\n"));
    out.push_str("# Probe:       crates/xtask/oracles/atom/probe.erl\n");
    out.push_str("# Inputs:      crates/xtask/oracles/atom/inputs.toml\n");
    out.push_str("#\n");
    out.push_str("# Schema:\n");
    out.push_str("#   [[entry]]\n");
    out.push_str("#   description -- human-readable label for the input case\n");
    out.push_str("#   input_hex   -- raw bytes fed to binary_to_atom/2, hex-encoded\n");
    out.push_str("#   encoding    -- \"utf8\" or \"latin1\"\n");
    out.push_str("#   outcome     -- \"ok\" or \"error\"\n");
    out.push_str("#   output_hex  -- (ok) atom_to_binary(atom, utf8), hex-encoded\n");
    out.push_str("#   reason      -- (error) the error class: badarg | system_limit\n");
    out.push('\n');
    out.push_str(&body);
    Ok(out)
}

fn write_oracle(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    fs::write(path, content).map_err(|e| format!("writing {}: {e}", path.display()))?;
    Ok(())
}

// ===========================================================================
// Elixir module oracle
// ===========================================================================

/// Generate the committed Elixir-module oracle.
///
/// Drives `probe.exs` against the curated inputs in
/// `oracles/elixir-module/inputs.toml` and writes
/// `crates/rizer-symbols/tests/fixtures/elixir_module_oracle.toml`.
///
/// Requires Elixir on PATH (pinned via `mise.toml`). See ADR 0008.
pub fn gen_elixir_module_oracle() -> Result<(), String> {
    let xtask_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let probe = xtask_dir.join(ELIXIR_MODULE_PROBE_REL);
    let inputs_path = xtask_dir.join(ELIXIR_MODULE_INPUTS_REL);
    let output_path = xtask_dir.join(ELIXIR_MODULE_ORACLE_REL);

    let inputs = load_elixir_inputs(&inputs_path)?;
    if inputs.is_empty() {
        return Err(format!(
            "no inputs declared in {}; refusing to write empty oracle",
            inputs_path.display()
        ));
    }

    let elixir_ver = elixir_version()?;
    let rows = drive_elixir_probe(&probe, &inputs)?;
    let body = render_elixir_oracle(&rows, &elixir_ver)?;
    write_oracle(&output_path, &body)?;
    eprintln!(
        "wrote {} oracle entries to {} (Elixir {elixir_ver})",
        rows.len(),
        output_path.display()
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Elixir input file schema
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct ElixirInputsFile {
    input: Vec<ElixirInputEntry>,
}

#[derive(Debug, Deserialize)]
struct ElixirInputEntry {
    description: String,
    module: String,
}

fn load_elixir_inputs(path: &Path) -> Result<Vec<ElixirInputEntry>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let parsed: ElixirInputsFile =
        toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display()))?;
    Ok(parsed.input)
}

// ---------------------------------------------------------------------------
// Elixir probe orchestration
// ---------------------------------------------------------------------------

fn elixir_version() -> Result<String, String> {
    let out = Command::new("elixir")
        .args(["--version"])
        .output()
        .map_err(|e| format!("spawning elixir: {e}"))?;
    if !out.status.success() {
        return Err("elixir --version exited non-zero".to_string());
    }
    // Output looks like:
    //   Erlang/OTP 28 [erts-16.2] [...]
    //   Elixir 1.19.4 (compiled with Erlang/OTP 28)
    let stdout = String::from_utf8_lossy(&out.stdout);
    for line in stdout.lines() {
        if line.starts_with("Elixir ") {
            return Ok(line.trim().to_string());
        }
    }
    // Fallback: return the whole trimmed output.
    Ok(stdout.trim().to_string())
}

#[derive(Debug)]
struct ElixirOracleRow {
    description: String,
    module: String,
    outcome: ElixirOutcome,
}

#[derive(Debug)]
enum ElixirOutcome {
    Ok { beam_atom: String },
    Error { reason: String },
}

fn drive_elixir_probe(
    probe: &Path,
    inputs: &[ElixirInputEntry],
) -> Result<Vec<ElixirOracleRow>, String> {
    let mut child = Command::new("elixir")
        .arg(probe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawning elixir {}: {e}", probe.display()))?;

    let mut sent: Vec<(String, String)> = Vec::with_capacity(inputs.len());
    {
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| "elixir stdin not piped".to_string())?;
        for entry in inputs {
            writeln!(stdin, "{}", entry.module)
                .map_err(|e| format!("writing to elixir stdin: {e}"))?;
            sent.push((entry.description.clone(), entry.module.clone()));
        }
    }

    let out = child
        .wait_with_output()
        .map_err(|e| format!("waiting for elixir: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("elixir exited non-zero: {stderr}"));
    }

    let stdout =
        String::from_utf8(out.stdout).map_err(|e| format!("elixir output not UTF-8: {e}"))?;
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.is_empty()).collect();
    if lines.len() != inputs.len() {
        return Err(format!(
            "expected {} probe output lines, got {} -- stderr was: {}",
            inputs.len(),
            lines.len(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let mut rows = Vec::with_capacity(inputs.len());
    for ((description, module), line) in sent.iter().zip(&lines) {
        let (input_echo, rest) = line
            .split_once('\t')
            .ok_or_else(|| format!("probe output line missing tab: {line:?}"))?;
        if input_echo != module.as_str() {
            return Err(format!(
                "probe output mismatch for {description:?}: got input echo {input_echo:?}, expected {module:?}"
            ));
        }
        let outcome = if let Some(beam_atom) = rest.strip_prefix("ok:") {
            ElixirOutcome::Ok {
                beam_atom: beam_atom.to_string(),
            }
        } else if let Some(reason) = rest.strip_prefix("error:") {
            ElixirOutcome::Error {
                reason: reason.to_string(),
            }
        } else {
            return Err(format!(
                "expected `ok:` or `error:` prefix in {rest:?} for {description:?}"
            ));
        };
        rows.push(ElixirOracleRow {
            description: description.clone(),
            module: module.clone(),
            outcome,
        });
    }

    rows.sort_by(|a, b| a.description.cmp(&b.description));
    Ok(rows)
}

// ---------------------------------------------------------------------------
// Elixir oracle TOML rendering
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct ElixirOracleFile {
    #[serde(rename = "entry")]
    entries: Vec<ElixirOracleEntry>,
}

#[derive(Serialize)]
struct ElixirOracleEntry {
    description: String,
    module: String,
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    beam_atom: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

fn render_elixir_oracle(rows: &[ElixirOracleRow], elixir_ver: &str) -> Result<String, String> {
    let entries: Vec<ElixirOracleEntry> = rows
        .iter()
        .map(|r| match &r.outcome {
            ElixirOutcome::Ok { beam_atom } => ElixirOracleEntry {
                description: r.description.clone(),
                module: r.module.clone(),
                outcome: "ok",
                beam_atom: Some(beam_atom.clone()),
                reason: None,
            },
            ElixirOutcome::Error { reason } => ElixirOracleEntry {
                description: r.description.clone(),
                module: r.module.clone(),
                outcome: "error",
                beam_atom: None,
                reason: Some(reason.clone()),
            },
        })
        .collect();

    let body = toml::to_string(&ElixirOracleFile { entries })
        .map_err(|e| format!("rendering oracle TOML: {e}"))?;

    let mut out = String::new();
    out.push_str("# elixir_module_oracle.toml -- committed differential oracle for\n");
    out.push_str("# rizer_symbols Elixir-module conversions.\n");
    out.push_str("#\n");
    out.push_str("# DO NOT HAND-EDIT. Regenerate with:\n");
    out.push_str("#   cargo xtask gen-elixir-module-oracle\n");
    out.push_str("#\n");
    out.push_str(&format!("# {elixir_ver}\n"));
    out.push_str("# Probe:   crates/xtask/oracles/elixir-module/probe.exs\n");
    out.push_str("# Inputs:  crates/xtask/oracles/elixir-module/inputs.toml\n");
    out.push_str("#\n");
    out.push_str("# Schema:\n");
    out.push_str("#   [[entry]]\n");
    out.push_str("#   description -- human-readable label for the input case\n");
    out.push_str("#   module      -- dotted Elixir module name as written in source\n");
    out.push_str("#   outcome     -- \"ok\" or \"error\"\n");
    out.push_str(
        "#   beam_atom   -- (ok) the canonical BEAM atom string from Atom.to_string(Module.concat(parts))\n",
    );
    out.push_str("#   reason      -- (error) the exception message from Module.concat\n");
    out.push('\n');
    out.push_str(&body);
    Ok(out)
}

// ===========================================================================
// ETF oracle
// ===========================================================================

/// Generate the committed ETF differential oracle.
///
/// Drives `probe.erl` against the curated Erlang term sources in
/// `oracles/etf/inputs.toml` and writes
/// `crates/rizer-etf/tests/fixtures/etf_oracle.toml`.
///
/// Requires OTP on PATH (pinned via `mise.toml`). See ADR 0008.
///
/// NOTE: Pid, Port, and Reference are NOT in the oracle input set --
/// they involve runtime state not expressible in stable source. They
/// are covered by decode unit tests and round-trip property tests.
pub fn gen_etf_oracle() -> Result<(), String> {
    let xtask_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let probe = xtask_dir.join("oracles/etf/probe.erl");
    let inputs_path = xtask_dir.join("oracles/etf/inputs.toml");
    let output_path = xtask_dir.join("../rizer-etf/tests/fixtures/etf_oracle.toml");

    let inputs = load_etf_inputs(&inputs_path)?;
    if inputs.is_empty() {
        return Err(format!(
            "no inputs declared in {}; refusing to write empty oracle",
            inputs_path.display()
        ));
    }

    let release = otp_release()?;
    let rows = drive_etf_probe(&probe, &inputs)?;
    let body = render_etf_oracle(&rows, &release)?;
    write_oracle(&output_path, &body)?;
    eprintln!(
        "wrote {} oracle entries to {} (OTP {release})",
        rows.len(),
        output_path.display()
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// ETF input file schema
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct EtfInputsFile {
    input: Vec<EtfInputEntry>,
}

#[derive(Debug, Deserialize)]
struct EtfInputEntry {
    description: String,
    source: String,
}

fn load_etf_inputs(path: &Path) -> Result<Vec<EtfInputEntry>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let parsed: EtfInputsFile =
        toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display()))?;
    Ok(parsed.input)
}

// ---------------------------------------------------------------------------
// ETF probe orchestration
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct EtfOracleRow {
    description: String,
    source: String,
    encoded_hex: String,
}

fn drive_etf_probe(probe: &Path, inputs: &[EtfInputEntry]) -> Result<Vec<EtfOracleRow>, String> {
    let mut child = Command::new("escript")
        .arg(probe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawning escript {}: {e}", probe.display()))?;

    let mut sent: Vec<(String, String)> = Vec::with_capacity(inputs.len());
    {
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| "escript stdin not piped".to_string())?;
        for entry in inputs {
            writeln!(stdin, "{}", entry.source)
                .map_err(|e| format!("writing to escript stdin: {e}"))?;
            sent.push((entry.description.clone(), entry.source.clone()));
        }
    }

    let out = child
        .wait_with_output()
        .map_err(|e| format!("waiting for escript: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("escript exited non-zero: {stderr}"));
    }

    let stdout =
        String::from_utf8(out.stdout).map_err(|e| format!("escript output not UTF-8: {e}"))?;
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.is_empty()).collect();
    if lines.len() != inputs.len() {
        return Err(format!(
            "expected {} probe output lines, got {} -- stderr was: {}",
            inputs.len(),
            lines.len(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let mut rows = Vec::with_capacity(inputs.len());
    for ((description, expected_source), line) in sent.iter().zip(&lines) {
        let (source_echo, encoded_hex) = line
            .split_once('\t')
            .ok_or_else(|| format!("probe output line missing tab: {line:?}"))?;
        if source_echo != expected_source.as_str() {
            return Err(format!(
                "probe output mismatch for {description:?}: got source echo {source_echo:?}, \
                 expected {expected_source:?}"
            ));
        }
        if encoded_hex.starts_with("scan_error:") || encoded_hex.starts_with("parse_error:") {
            return Err(format!(
                "probe returned error for {description:?} ({expected_source:?}): {encoded_hex}"
            ));
        }
        rows.push(EtfOracleRow {
            description: description.clone(),
            source: expected_source.clone(),
            encoded_hex: encoded_hex.to_string(),
        });
    }

    Ok(rows)
}

// ---------------------------------------------------------------------------
// ETF oracle TOML rendering
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct EtfOracleFile {
    #[serde(rename = "entry")]
    entries: Vec<EtfOracleEntry>,
}

#[derive(Serialize)]
struct EtfOracleEntry {
    description: String,
    source: String,
    encoded_hex: String,
}

fn render_etf_oracle(rows: &[EtfOracleRow], otp_release: &str) -> Result<String, String> {
    let entries: Vec<EtfOracleEntry> = rows
        .iter()
        .map(|r| EtfOracleEntry {
            description: r.description.clone(),
            source: r.source.clone(),
            encoded_hex: r.encoded_hex.clone(),
        })
        .collect();

    let body = toml::to_string(&EtfOracleFile { entries })
        .map_err(|e| format!("rendering oracle TOML: {e}"))?;

    let mut out = String::new();
    out.push_str("# etf_oracle.toml -- committed differential oracle for rizer-etf\n");
    out.push_str("#\n");
    out.push_str("# DO NOT HAND-EDIT. Regenerate with:\n");
    out.push_str("#   cargo xtask gen-etf-oracle\n");
    out.push_str("#\n");
    out.push_str(&format!("# OTP release: {otp_release}\n"));
    out.push_str("# Probe:       crates/xtask/oracles/etf/probe.erl\n");
    out.push_str("# Inputs:      crates/xtask/oracles/etf/inputs.toml\n");
    out.push_str("#\n");
    out.push_str("# Schema:\n");
    out.push_str("#   [[entry]]\n");
    out.push_str("#   description  -- human-readable label for the term being encoded\n");
    out.push_str(
        "#   source       -- Erlang source text fed to erl_scan + erl_parse + term_to_binary/1\n",
    );
    out.push_str(
        "#   encoded_hex  -- hex-encoded bytes from term_to_binary/1 (includes 131 prefix)\n",
    );
    out.push_str("#\n");
    out.push_str("# NOTE: Pid, Port, and Reference are absent -- they involve runtime\n");
    out.push_str("# state not expressible in stable source. Covered by decode unit tests\n");
    out.push_str("# and round-trip property tests.\n");
    out.push('\n');
    out.push_str(&body);
    Ok(out)
}
