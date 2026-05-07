//! Oracle generation: drives canonical implementations against
//! curated input sets and writes the committed oracle files.
//!
//! See ADR 0008 for the discipline. Per-language probe sources
//! (`oracles/<crate>/probe.erl`, `probe.exs`, etc.) and curated
//! input lists (`oracles/<crate>/inputs.toml`) live alongside this
//! module so each language's logic stays in its own file.
//!
//! ## Structure
//!
//! Three things are genuinely shared across every oracle:
//! generic input-TOML loading, probe-process orchestration
//! (spawn + pipe stdin + collect stdout + check exit), and
//! oracle-file writing (provenance header + serde TOML body +
//! mkdir + write). Those live in the helpers section. Each
//! oracle then has its own input schema, output schema,
//! per-line parser, and provenance text -- the bits that genuinely
//! differ. When the fourth oracle lands, splitting this file into
//! `oracle/atom.rs`, `oracle/elixir_module.rs`, `oracle/etf.rs`
//! plus a thin `oracle/mod.rs` is the natural next step.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

// ===========================================================================
// Shared helpers
// ===========================================================================

fn xtask_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Deserialize a `[[input]]`-array TOML into a typed vector.
fn load_inputs<T>(path: &Path) -> Result<Vec<T>, String>
where
    T: serde::de::DeserializeOwned,
{
    #[derive(Deserialize)]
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
fn run_command(cmd: &mut Command, what: &str) -> Result<String, String> {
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
fn run_probe(mut cmd: Command, stdin_lines: &[String]) -> Result<Vec<String>, String> {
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
fn render_body<T: Serialize>(entries: Vec<T>) -> Result<String, String> {
    #[derive(Serialize)]
    struct Wrap<T> {
        entry: Vec<T>,
    }
    toml::to_string(&Wrap { entry: entries }).map_err(|e| format!("rendering oracle TOML: {e}"))
}

/// Write a provenance header followed by the rendered TOML body.
fn write_oracle_file(path: &Path, header: &str, body: &str) -> Result<(), String> {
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

// ===========================================================================
// Atom oracle (rizer-symbols::Atom vs OTP binary_to_atom/2)
// ===========================================================================

const ATOM_PROBE_REL: &str = "oracles/atom/probe.erl";
const ATOM_INPUTS_REL: &str = "oracles/atom/inputs.toml";
const ATOM_ORACLE_REL: &str = "../rizer-symbols/tests/fixtures/atom_oracle.toml";

#[derive(Debug, Deserialize)]
struct AtomInput {
    description: String,
    encoding: String,
    hex_input: Option<String>,
    repeat_unit: Option<String>,
    repeat_count: Option<usize>,
}

impl AtomInput {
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

#[derive(Serialize)]
struct AtomEntry {
    description: String,
    input_hex: String,
    encoding: String,
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

fn parse_atom_line(input: &AtomInput, hex: &str, line: &str) -> Result<AtomEntry, String> {
    let parts: Vec<&str> = line.splitn(3, '\t').collect();
    if parts.len() != 3 {
        return Err(format!("malformed probe line: {line:?}"));
    }
    if parts[0] != hex || parts[1] != input.encoding {
        return Err(format!(
            "probe output mismatch for {:?}: got {}/{}, expected {hex}/{}",
            input.description, parts[0], parts[1], input.encoding,
        ));
    }
    let (outcome, output_hex, reason) = if let Some(h) = parts[2].strip_prefix("ok:") {
        ("ok", Some(h.to_string()), None)
    } else if let Some(r) = parts[2].strip_prefix("error:") {
        ("error", None, Some(r.to_string()))
    } else {
        return Err(format!(
            "expected `ok:` or `error:` prefix in {:?}",
            parts[2]
        ));
    };
    Ok(AtomEntry {
        description: input.description.clone(),
        input_hex: hex.to_string(),
        encoding: input.encoding.clone(),
        outcome,
        output_hex,
        reason,
    })
}

fn otp_release() -> Result<String, String> {
    let mut cmd = Command::new("erl");
    cmd.args([
        "-noshell",
        "-eval",
        "io:format(\"~s~n\", [erlang:system_info(otp_release)]), init:stop().",
    ]);
    Ok(run_command(&mut cmd, "erl")?.trim().to_string())
}

pub fn gen_atom_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(ATOM_PROBE_REL);
    let output = dir.join(ATOM_ORACLE_REL);

    let inputs: Vec<AtomInput> = load_inputs(&dir.join(ATOM_INPUTS_REL))?;
    let hexes: Vec<String> = inputs
        .iter()
        .map(|i| i.hex_bytes())
        .collect::<Result<_, _>>()?;
    let stdin_lines: Vec<String> = inputs
        .iter()
        .zip(&hexes)
        .map(|(i, h)| format!("{h}\t{}", i.encoding))
        .collect();

    let release = otp_release()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let mut entries: Vec<AtomEntry> = inputs
        .iter()
        .zip(&hexes)
        .zip(&lines)
        .map(|((input, hex), line)| parse_atom_line(input, hex, line))
        .collect::<Result<_, _>>()?;
    entries.sort_by(|a, b| a.description.cmp(&b.description));

    let header = format!(
        "# atom_oracle.toml -- committed differential oracle for rizer_symbols::Atom\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-atom-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/atom/probe.erl\n\
         # Inputs:      crates/xtask/oracles/atom/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description -- human-readable label for the input case\n\
         #   input_hex   -- raw bytes fed to binary_to_atom/2, hex-encoded\n\
         #   encoding    -- \"utf8\" or \"latin1\"\n\
         #   outcome     -- \"ok\" or \"error\"\n\
         #   output_hex  -- (ok) atom_to_binary(atom, utf8), hex-encoded\n\
         #   reason      -- (error) the error class: badarg | system_limit\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {} oracle entries to {} (OTP {release})",
        count,
        output.display()
    );
    Ok(())
}

// ===========================================================================
// Elixir-module oracle (rizer-symbols cross-language conversions vs
// Elixir Module.concat)
// ===========================================================================

const ELIXIR_PROBE_REL: &str = "oracles/elixir-module/probe.exs";
const ELIXIR_INPUTS_REL: &str = "oracles/elixir-module/inputs.toml";
const ELIXIR_ORACLE_REL: &str = "../rizer-symbols/tests/fixtures/elixir_module_oracle.toml";

#[derive(Debug, Deserialize)]
struct ElixirInput {
    description: String,
    module: String,
}

#[derive(Serialize)]
struct ElixirEntry {
    description: String,
    module: String,
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    beam_atom: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

fn parse_elixir_line(input: &ElixirInput, line: &str) -> Result<ElixirEntry, String> {
    let (echo, rest) = line
        .split_once('\t')
        .ok_or_else(|| format!("probe output line missing tab: {line:?}"))?;
    if echo != input.module {
        return Err(format!(
            "probe output mismatch for {:?}: got input echo {echo:?}, expected {:?}",
            input.description, input.module
        ));
    }
    let (outcome, beam_atom, reason) = if let Some(a) = rest.strip_prefix("ok:") {
        ("ok", Some(a.to_string()), None)
    } else if let Some(r) = rest.strip_prefix("error:") {
        ("error", None, Some(r.to_string()))
    } else {
        return Err(format!(
            "expected `ok:` or `error:` prefix in {rest:?} for {:?}",
            input.description
        ));
    };
    Ok(ElixirEntry {
        description: input.description.clone(),
        module: input.module.clone(),
        outcome,
        beam_atom,
        reason,
    })
}

fn elixir_version() -> Result<String, String> {
    let mut cmd = Command::new("elixir");
    cmd.args(["--version"]);
    let stdout = run_command(&mut cmd, "elixir --version")?;
    for line in stdout.lines() {
        if line.starts_with("Elixir ") {
            return Ok(line.trim().to_string());
        }
    }
    Ok(stdout.trim().to_string())
}

pub fn gen_elixir_module_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(ELIXIR_PROBE_REL);
    let output = dir.join(ELIXIR_ORACLE_REL);

    let inputs: Vec<ElixirInput> = load_inputs(&dir.join(ELIXIR_INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(|i| i.module.clone()).collect();

    let elixir_ver = elixir_version()?;

    let mut probe_cmd = Command::new("elixir");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let mut entries: Vec<ElixirEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_elixir_line(input, line))
        .collect::<Result<_, _>>()?;
    entries.sort_by(|a, b| a.description.cmp(&b.description));

    let header = format!(
        "# elixir_module_oracle.toml -- committed differential oracle for\n\
         # rizer_symbols Elixir-module conversions.\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-elixir-module-oracle\n\
         #\n\
         # {elixir_ver}\n\
         # Probe:   crates/xtask/oracles/elixir-module/probe.exs\n\
         # Inputs:  crates/xtask/oracles/elixir-module/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description -- human-readable label for the input case\n\
         #   module      -- dotted Elixir module name as written in source\n\
         #   outcome     -- \"ok\" or \"error\"\n\
         #   beam_atom   -- (ok) the canonical BEAM atom string from Atom.to_string(Module.concat(parts))\n\
         #   reason      -- (error) the exception message from Module.concat\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {} oracle entries to {} ({elixir_ver})",
        count,
        output.display()
    );
    Ok(())
}

// ===========================================================================
// ETF oracle (rizer-etf vs OTP term_to_binary/1)
// ===========================================================================

const ETF_PROBE_REL: &str = "oracles/etf/probe.erl";
const ETF_INPUTS_REL: &str = "oracles/etf/inputs.toml";
const ETF_ORACLE_REL: &str = "../rizer-etf/tests/fixtures/etf_oracle.toml";

#[derive(Debug, Deserialize)]
struct EtfInput {
    description: String,
    source: String,
}

#[derive(Serialize)]
struct EtfEntry {
    description: String,
    source: String,
    encoded_hex: String,
}

fn parse_etf_line(input: &EtfInput, line: &str) -> Result<EtfEntry, String> {
    let (echo, encoded_hex) = line
        .split_once('\t')
        .ok_or_else(|| format!("probe output line missing tab: {line:?}"))?;
    if echo != input.source {
        return Err(format!(
            "probe output mismatch for {:?}: got source echo {echo:?}, expected {:?}",
            input.description, input.source
        ));
    }
    if encoded_hex.starts_with("scan_error:") || encoded_hex.starts_with("parse_error:") {
        return Err(format!(
            "probe returned error for {:?} ({:?}): {encoded_hex}",
            input.description, input.source
        ));
    }
    Ok(EtfEntry {
        description: input.description.clone(),
        source: input.source.clone(),
        encoded_hex: encoded_hex.to_string(),
    })
}

pub fn gen_etf_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(ETF_PROBE_REL);
    let output = dir.join(ETF_ORACLE_REL);

    let inputs: Vec<EtfInput> = load_inputs(&dir.join(ETF_INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(|i| i.source.clone()).collect();

    let release = otp_release()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<EtfEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_etf_line(input, line))
        .collect::<Result<_, _>>()?;
    // Note: ETF oracle preserves input order (no sort) so entries
    // line up with the curated input progression in inputs.toml.

    let header = format!(
        "# etf_oracle.toml -- committed differential oracle for rizer-etf\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-etf-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/etf/probe.erl\n\
         # Inputs:      crates/xtask/oracles/etf/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- human-readable label for the term being encoded\n\
         #   source       -- Erlang source text fed to erl_scan + erl_parse + term_to_binary/1\n\
         #   encoded_hex  -- hex-encoded bytes from term_to_binary/1 (includes 131 prefix)\n\
         #\n\
         # NOTE: Pid, Port, and Reference are absent -- they involve runtime\n\
         # state not expressible in stable source. Covered by decode unit tests\n\
         # and round-trip property tests.\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {} oracle entries to {} (OTP {release})",
        count,
        output.display()
    );
    Ok(())
}

// ===========================================================================
// BeamFormat oracle (rizer-beam-format structural decoders vs beam_lib)
// ===========================================================================

const BEAM_FORMAT_PROBE_REL: &str = "oracles/beam-format/probe.erl";
const BEAM_FORMAT_INPUTS_REL: &str = "oracles/beam-format/inputs.toml";
const BEAM_FORMAT_ORACLE_REL: &str = "../rizer-beam-format/tests/fixtures/beam_oracle.toml";

#[derive(Debug, Deserialize)]
struct BeamFormatInput {
    description: String,
    path: String,
}

#[derive(Serialize, Deserialize)]
struct BeamFormatEntry {
    description: String,
    path: String,
    digest_hex: String,
}

pub fn gen_beam_format_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    // Workspace root is one level above the xtask crate directory.
    let workspace_root = dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let probe = dir.join(BEAM_FORMAT_PROBE_REL);
    let output = dir.join(BEAM_FORMAT_ORACLE_REL);

    let inputs: Vec<BeamFormatInput> = load_inputs(&dir.join(BEAM_FORMAT_INPUTS_REL))?;

    // The probe expects absolute paths, one per stdin line.
    let stdin_lines: Vec<String> = inputs
        .iter()
        .map(|i| {
            workspace_root
                .join(&i.path)
                .to_str()
                .ok_or_else(|| format!("non-UTF-8 path for {:?}", i.description))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    let release = otp_release()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<BeamFormatEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, digest_hex)| BeamFormatEntry {
            description: input.description.clone(),
            path: input.path.clone(),
            digest_hex: digest_hex.clone(),
        })
        .collect();

    let header = format!(
        "# beam_oracle.toml -- committed differential oracle for rizer-beam-format\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-beam-format-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/beam-format/probe.erl\n\
         # Inputs:      crates/xtask/oracles/beam-format/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description -- human-readable label for the fixture\n\
         #   path        -- workspace-relative path to the .beam fixture\n\
         #   digest_hex  -- hex-encoded ETF from beam_lib:chunks/2 structural digest\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {} oracle entries to {} (OTP {release})",
        count,
        output.display()
    );
    Ok(())
}
